//! Approved and pending engines; atomic file writes. Slice S5. High review.
//!
//! One TOML file, [`Paths::approvals`] (0600 in the 0700 home), holds every
//! engine-trust decision of this machine:
//! - `approved`: engine keys allowed to use our link server (clipboard, services);
//! - `pending`: unknown keys that proved they own their key and asked to connect,
//!   with first/last seen time and the name and endpoint id they *claimed*
//!   (capped at [`PENDING_CAP`]; when full, new keys are not recorded);
//! - `denied`: keys the user denied or revoked; rejected and not re-listed as
//!   pending (capped at [`DENIED_CAP`], oldest dropped);
//! - `pinned`: server keys of peers *we* connected to, per Rayfish endpoint id
//!   (trust on first use, like SSH `known_hosts`).
//!
//! Concurrency: every change is read → modify → write of the whole file, done on
//! a blocking thread while holding the store's `std::sync::Mutex`. Clones of an
//! [`ApprovalStore`] share that mutex, so tasks in one process never lose an
//! update as long as they use clones of one store per file (the engine owns one).
//! Each write goes to a 0600 temp file and is renamed over the old file, so a
//! reader (or a crash) sees the old or the new file, never half of one.
//! Cross-process locking (CLI `approve` while the engine runs) is slice S6: it
//! adds a file lock inside the same critical section ([`ApprovalStore::update`]).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::Paths;
use crate::error::{NestError, Result};
use crate::identity::{PublicKey, private_fs};

/// Most pending requests kept. New unknown keys are dropped while full, so a
/// flood cannot push out requests already listed; `deny` makes room.
pub const PENDING_CAP: usize = 50;
/// Most denied keys remembered; the oldest is forgotten first.
pub const DENIED_CAP: usize = 256;
/// Largest approvals file we read (hostile or broken files must not eat memory).
pub const MAX_FILE_LEN: u64 = 1024 * 1024;
/// Longest claimed machine name, in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Longest claimed Rayfish endpoint id, in bytes.
pub const MAX_ENDPOINT_ID_LEN: usize = 128;

/// Who a connecting engine says it is. The key is proven (handshake signature);
/// `name` and `endpoint_id` are only claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerClaim {
    pub key: PublicKey,
    pub name: String,
    pub endpoint_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedPeer {
    pub key: PublicKey,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub endpoint_id: String,
    /// Unix seconds.
    #[serde(default)]
    pub approved_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPeer {
    pub key: PublicKey,
    /// Claimed at first contact; not updated by later attempts.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub endpoint_id: String,
    /// Unix seconds.
    #[serde(default)]
    pub first_seen: u64,
    #[serde(default)]
    pub last_seen: u64,
    #[serde(default)]
    pub attempts: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeniedPeer {
    pub key: PublicKey,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub endpoint_id: String,
    #[serde(default)]
    pub denied_at: u64,
}

/// A server key we pinned for a peer we dial (TOFU).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedServer {
    pub endpoint_id: String,
    pub key: PublicKey,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub pinned_at: u64,
}

/// The whole file. Unknown future fields are ignored; missing ones default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approvals {
    #[serde(default)]
    pub approved: Vec<ApprovedPeer>,
    #[serde(default)]
    pub pending: Vec<PendingPeer>,
    #[serde(default)]
    pub denied: Vec<DeniedPeer>,
    #[serde(default)]
    pub pinned: Vec<PinnedServer>,
}

/// What the link server does with a connecting key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Approved(Box<ApprovedPeer>),
    /// Unknown key, now listed (or already listed) as pending.
    Pending,
    /// Unknown key, not listed because the pending list is full.
    PendingFull,
    /// Denied or revoked earlier.
    Denied,
}

impl Admission {
    pub fn is_approved(&self) -> bool {
        matches!(self, Admission::Approved(_))
    }
}

impl Approvals {
    pub fn approved_entry(&self, key: &PublicKey) -> Option<&ApprovedPeer> {
        self.approved.iter().find(|p| &p.key == key)
    }

    /// Decide on a key whose signature was verified; records pending.
    /// Returns whether the data changed.
    pub fn admit(&mut self, claim: &PeerClaim, now: u64) -> (Admission, bool) {
        if let Some(a) = self.approved_entry(&claim.key) {
            return (Admission::Approved(Box::new(a.clone())), false);
        }
        if self.denied.iter().any(|d| d.key == claim.key) {
            return (Admission::Denied, false);
        }
        if let Some(p) = self.pending.iter_mut().find(|p| p.key == claim.key) {
            p.last_seen = now;
            p.attempts = p.attempts.saturating_add(1);
            return (Admission::Pending, true);
        }
        if self.pending.len() >= PENDING_CAP {
            return (Admission::PendingFull, false);
        }
        self.pending.push(PendingPeer {
            key: claim.key,
            name: clean(&claim.name, MAX_NAME_LEN),
            endpoint_id: clean(&claim.endpoint_id, MAX_ENDPOINT_ID_LEN),
            first_seen: now,
            last_seen: now,
            attempts: 1,
        });
        (Admission::Pending, true)
    }

    /// Move a pending (or denied) key to approved. `name` overrides the claimed name.
    pub fn approve(
        &mut self,
        key: &PublicKey,
        name: Option<&str>,
        now: u64,
    ) -> Result<ApprovedPeer> {
        if let Some(a) = self.approved_entry(key) {
            return Ok(a.clone());
        }
        let (claimed, endpoint_id) =
            if let Some(i) = self.pending.iter().position(|p| &p.key == key) {
                let p = self.pending.remove(i);
                (p.name, p.endpoint_id)
            } else if let Some(i) = self.denied.iter().position(|d| &d.key == key) {
                let d = self.denied.remove(i);
                (d.name, d.endpoint_id)
            } else {
                return Err(not_found(key));
            };
        let entry = ApprovedPeer {
            key: *key,
            name: name.map_or(claimed, |n| clean(n, MAX_NAME_LEN)),
            endpoint_id,
            approved_at: now,
        };
        self.approved.push(entry.clone());
        Ok(entry)
    }

    /// Refuse a pending key; it stays refused until approved.
    pub fn deny(&mut self, key: &PublicKey, now: u64) -> Result<()> {
        let i = self
            .pending
            .iter()
            .position(|p| &p.key == key)
            .ok_or_else(|| not_found(key))?;
        let p = self.pending.remove(i);
        self.push_denied(p.key, p.name, p.endpoint_id, now);
        Ok(())
    }

    /// Withdraw an approval; the key is rejected from now on.
    pub fn revoke(&mut self, key: &PublicKey, now: u64) -> Result<()> {
        let i = self
            .approved
            .iter()
            .position(|p| &p.key == key)
            .ok_or_else(|| not_found(key))?;
        let a = self.approved.remove(i);
        self.push_denied(a.key, a.name, a.endpoint_id, now);
        Ok(())
    }

    fn push_denied(&mut self, key: PublicKey, name: String, endpoint_id: String, now: u64) {
        self.denied.retain(|d| d.key != key);
        while self.denied.len() >= DENIED_CAP {
            self.denied.remove(0);
        }
        self.denied.push(DeniedPeer {
            key,
            name,
            endpoint_id,
            denied_at: now,
        });
    }

    /// TOFU pin of a server key for `endpoint_id`. Returns whether it was new.
    /// A different key for a pinned endpoint is a hard error.
    pub fn pin_server(
        &mut self,
        endpoint_id: &str,
        key: &PublicKey,
        name: &str,
        now: u64,
    ) -> Result<bool> {
        match self.pinned.iter().find(|p| p.endpoint_id == endpoint_id) {
            Some(p) if &p.key == key => Ok(false),
            Some(p) => Err(NestError::HostKeyMismatch {
                peer: peer_label(name, endpoint_id),
                expected: p.key.fingerprint(),
                found: key.fingerprint(),
            }),
            None => {
                self.pinned.push(PinnedServer {
                    endpoint_id: endpoint_id.to_owned(),
                    key: *key,
                    name: clean(name, MAX_NAME_LEN),
                    pinned_at: now,
                });
                Ok(true)
            }
        }
    }

    /// Forget the pinned server key of `endpoint_id` (`trust-reset`).
    pub fn unpin(&mut self, endpoint_id: &str) -> bool {
        let before = self.pinned.len();
        self.pinned.retain(|p| p.endpoint_id != endpoint_id);
        before != self.pinned.len()
    }
}

fn peer_label(name: &str, endpoint_id: &str) -> String {
    if name.is_empty() {
        endpoint_id.to_owned()
    } else {
        name.to_owned()
    }
}

fn not_found(key: &PublicKey) -> NestError {
    NestError::NotFound {
        path: key.fingerprint(),
    }
}

/// Drop control characters and cut to `max` bytes on a char boundary.
pub(crate) fn clean(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

struct Inner {
    paths: Paths,
    /// Serializes read-modify-write of the file within this process.
    lock: Mutex<()>,
    clock: Clock,
}

/// Handle on `approvals.toml`. Cheap to clone; clones share one write lock.
/// Opening touches nothing on disk.
#[derive(Clone)]
pub struct ApprovalStore {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ApprovalStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalStore")
            .field("path", &self.path())
            .finish()
    }
}

impl ApprovalStore {
    pub fn new(paths: &Paths) -> Self {
        Self::with_clock(paths, Arc::new(unix_now))
    }

    /// Test hook: a store whose timestamps come from `clock` (unix seconds).
    pub fn with_clock(paths: &Paths, clock: Clock) -> Self {
        Self {
            inner: Arc::new(Inner {
                paths: paths.clone(),
                lock: Mutex::new(()),
                clock,
            }),
        }
    }

    pub fn path(&self) -> PathBuf {
        self.inner.paths.approvals()
    }

    /// Current contents (empty if the file does not exist yet).
    pub async fn load(&self) -> Result<Approvals> {
        let inner = self.inner.clone();
        run_blocking(move || {
            let _g = inner.lock.lock().unwrap_or_else(|e| e.into_inner());
            read_file(&inner.paths)
        })
        .await
    }

    /// Read → `f` → write, atomically with respect to other users of this
    /// store. The file is written only if `f` returns `Ok((_, true))`.
    pub async fn update<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Approvals, u64) -> Result<(T, bool)> + Send + 'static,
    {
        let inner = self.inner.clone();
        run_blocking(move || {
            let _g = inner.lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut data = read_file(&inner.paths)?;
            let (out, changed) = f(&mut data, (inner.clock)())?;
            if changed {
                write_file(&inner.paths, &data)?;
            }
            Ok(out)
        })
        .await
    }

    /// Server side: decide on a verified key, recording it as pending if unknown.
    pub async fn admit(&self, claim: PeerClaim) -> Result<Admission> {
        self.update(move |d, now| Ok(d.admit(&claim, now))).await
    }

    pub async fn approve(&self, key: PublicKey, name: Option<String>) -> Result<ApprovedPeer> {
        self.update(move |d, now| Ok((d.approve(&key, name.as_deref(), now)?, true)))
            .await
    }

    pub async fn deny(&self, key: PublicKey) -> Result<()> {
        self.update(move |d, now| Ok((d.deny(&key, now)?, true)))
            .await
    }

    pub async fn revoke(&self, key: PublicKey) -> Result<()> {
        self.update(move |d, now| Ok((d.revoke(&key, now)?, true)))
            .await
    }

    /// Client side: pin `key` for `endpoint_id` on first use; refuse a change.
    pub async fn pin_server(
        &self,
        endpoint_id: String,
        key: PublicKey,
        name: String,
    ) -> Result<()> {
        self.update(move |d, now| {
            let new = d.pin_server(&endpoint_id, &key, &name, now)?;
            Ok(((), new))
        })
        .await
    }

    pub async fn unpin(&self, endpoint_id: String) -> Result<bool> {
        self.update(move |d, _| {
            let removed = d.unpin(&endpoint_id);
            Ok((removed, removed))
        })
        .await
    }
}

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| NestError::Io(std::io::Error::other(format!("approvals task: {e}"))))?
}

fn read_file(paths: &Paths) -> Result<Approvals> {
    let path = paths.approvals();
    match private_fs::check_private_dir(paths.home()) {
        Ok(()) => {}
        Err(NestError::NotFound { .. }) => return Ok(Approvals::default()),
        Err(e) => return Err(e),
    }
    let bytes = match private_fs::read_private_file(&path, MAX_FILE_LEN) {
        Ok(b) => b,
        Err(NestError::NotFound { .. }) => return Ok(Approvals::default()),
        Err(e) => return Err(e),
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| NestError::Config(format!("{} is not UTF-8", path.display())))?;
    // A broken file is an error, never silently treated as empty (that would
    // drop approvals and denials).
    toml::from_str(text)
        .map_err(|e| NestError::Config(format!("cannot read {}: {}", path.display(), e.message())))
}

fn write_file(paths: &Paths, data: &Approvals) -> Result<()> {
    private_fs::ensure_private_dir(paths.home())?;
    let text = toml::to_string(data)
        .map_err(|e| NestError::Config(format!("cannot encode approvals: {e}")))?;
    private_fs::write_private_file_atomic(&paths.approvals(), text.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::identity::Identity;

    fn key() -> PublicKey {
        Identity::generate().unwrap().public_key()
    }

    fn claim(key: PublicKey, name: &str) -> PeerClaim {
        PeerClaim {
            key,
            name: name.into(),
            endpoint_id: format!("ep-{name}"),
        }
    }

    fn store() -> (tempfile::TempDir, ApprovalStore, Arc<AtomicU64>) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("nest home")).unwrap();
        let t = Arc::new(AtomicU64::new(1_000));
        let tc = t.clone();
        let s = ApprovalStore::with_clock(&paths, Arc::new(move || tc.load(Ordering::SeqCst)));
        (tmp, s, t)
    }

    #[tokio::test]
    async fn unknown_key_becomes_pending_once() {
        let (_t, s, _) = store();
        let k = key();
        assert_eq!(
            s.admit(claim(k, "laptop")).await.unwrap(),
            Admission::Pending
        );
        let d = s.load().await.unwrap();
        assert_eq!(d.pending.len(), 1);
        assert_eq!(d.pending[0].name, "laptop");
        assert_eq!(d.pending[0].endpoint_id, "ep-laptop");
        assert_eq!(d.pending[0].first_seen, 1_000);
        assert!(d.approved.is_empty());
        let mode = std::fs::metadata(s.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[tokio::test]
    async fn repeat_attempts_update_last_seen_without_duplicates() {
        let (_t, s, clock) = store();
        let k = key();
        s.admit(claim(k, "laptop")).await.unwrap();
        clock.store(2_000, Ordering::SeqCst);
        // A repeat with another claimed name does not rename the request.
        s.admit(claim(k, "evil")).await.unwrap();
        clock.store(3_000, Ordering::SeqCst);
        s.admit(claim(k, "laptop")).await.unwrap();
        let d = s.load().await.unwrap();
        assert_eq!(d.pending.len(), 1);
        let p = &d.pending[0];
        assert_eq!((p.first_seen, p.last_seen, p.attempts), (1_000, 3_000, 3));
        assert_eq!(p.name, "laptop");
    }

    #[tokio::test]
    async fn pending_is_capped_at_50() {
        let (_t, s, _) = store();
        let first: Vec<PublicKey> = (0..PENDING_CAP).map(|_| key()).collect();
        for (i, k) in first.iter().enumerate() {
            assert_eq!(
                s.admit(claim(*k, &format!("m{i}"))).await.unwrap(),
                Admission::Pending
            );
        }
        assert_eq!(
            s.admit(claim(key(), "late")).await.unwrap(),
            Admission::PendingFull
        );
        let d = s.load().await.unwrap();
        assert_eq!(d.pending.len(), PENDING_CAP);
        assert!(d.pending.iter().zip(&first).all(|(p, k)| &p.key == k));
        // Denying one makes room.
        s.deny(first[0]).await.unwrap();
        let newcomer = key();
        assert_eq!(
            s.admit(claim(newcomer, "new")).await.unwrap(),
            Admission::Pending
        );
    }

    #[tokio::test]
    async fn approve_deny_revoke_flow() {
        let (_t, s, _) = store();
        let (a, b) = (key(), key());
        s.admit(claim(a, "a")).await.unwrap();
        s.admit(claim(b, "b")).await.unwrap();

        let entry = s.approve(a, Some("desk\u{1b}[31m".into())).await.unwrap();
        assert_eq!(entry.name, "desk[31m", "control chars are dropped");
        assert!(s.admit(claim(a, "a")).await.unwrap().is_approved());

        s.deny(b).await.unwrap();
        assert_eq!(s.admit(claim(b, "b")).await.unwrap(), Admission::Denied);
        assert!(
            s.load().await.unwrap().pending.is_empty(),
            "denied is not re-listed"
        );

        s.revoke(a).await.unwrap();
        assert_eq!(s.admit(claim(a, "a")).await.unwrap(), Admission::Denied);

        // A revoked or denied key can be approved again on purpose.
        s.approve(b, None).await.unwrap();
        assert!(s.admit(claim(b, "b")).await.unwrap().is_approved());

        // Unknown keys cannot be approved, denied or revoked.
        let unknown = key();
        assert!(matches!(
            s.approve(unknown, None).await,
            Err(NestError::NotFound { .. })
        ));
        assert!(s.deny(unknown).await.is_err());
        assert!(s.revoke(unknown).await.is_err());
    }

    #[tokio::test]
    async fn file_round_trips_and_ignores_unknown_fields() {
        let (_t, s, _) = store();
        let k = key();
        s.admit(claim(k, "a")).await.unwrap();
        s.approve(k, None).await.unwrap();
        s.pin_server("ep-x".into(), key(), "x".into())
            .await
            .unwrap();
        let mut text = std::fs::read_to_string(s.path()).unwrap();
        text.push_str("\nfuture_field = 1\n");
        std::fs::write(s.path(), text).unwrap();
        let d = s.load().await.unwrap();
        assert_eq!(d.approved.len(), 1);
        assert_eq!(d.pinned.len(), 1);
    }

    #[tokio::test]
    async fn broken_or_open_file_is_refused() {
        let (_t, s, _) = store();
        s.admit(claim(key(), "a")).await.unwrap();
        std::fs::set_permissions(s.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        let msg = s.load().await.unwrap_err().to_string();
        assert!(msg.contains("chmod 600"), "{msg}");
        // Writes refuse too (they read first), so nothing is overwritten.
        assert!(s.admit(claim(key(), "b")).await.is_err());

        std::fs::set_permissions(s.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(s.path(), "approved = 7").unwrap();
        assert!(matches!(s.load().await, Err(NestError::Config(_))));
    }

    #[tokio::test]
    async fn symlinked_file_is_refused() {
        let (t, s, _) = store();
        s.admit(claim(key(), "a")).await.unwrap();
        let other = t.path().join("elsewhere.toml");
        std::fs::rename(s.path(), &other).unwrap();
        std::os::unix::fs::symlink(&other, s.path()).unwrap();
        assert!(s.load().await.unwrap_err().to_string().contains("symlink"));
        assert!(s.admit(claim(key(), "b")).await.is_err());
    }

    #[tokio::test]
    async fn pin_is_trust_on_first_use_and_refuses_change() {
        let (_t, s, _) = store();
        let (k1, k2) = (key(), key());
        s.pin_server("ep-1".into(), k1, "desk".into())
            .await
            .unwrap();
        s.pin_server("ep-1".into(), k1, "desk".into())
            .await
            .unwrap();
        let err = s
            .pin_server("ep-1".into(), k2, "desk".into())
            .await
            .unwrap_err();
        match &err {
            NestError::HostKeyMismatch {
                peer,
                expected,
                found,
            } => {
                assert_eq!(peer, "desk");
                assert_eq!(expected, &k1.fingerprint());
                assert_eq!(found, &k2.fingerprint());
            }
            other => panic!("{other:?}"),
        }
        assert!(s.unpin("ep-1".into()).await.unwrap());
        s.pin_server("ep-1".into(), k2, "desk".into())
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_updates_lose_nothing() {
        let (_t, s, _) = store();
        let tasks: Vec<_> = (0..40)
            .map(|i| {
                let s = s.clone();
                tokio::spawn(async move { s.admit(claim(key(), &format!("m{i}"))).await })
            })
            .collect();
        for t in tasks {
            assert_eq!(t.await.unwrap().unwrap(), Admission::Pending);
        }
        assert_eq!(s.load().await.unwrap().pending.len(), 40);
    }

    #[test]
    fn clean_cuts_on_char_boundary() {
        assert_eq!(clean("ééé", 5), "éé");
        assert_eq!(clean("a\nb\tc", 10), "abc");
    }

    #[test]
    fn denied_list_is_capped() {
        let mut d = Approvals::default();
        let keys: Vec<PublicKey> = (0..DENIED_CAP + 3).map(|_| key()).collect();
        for k in &keys {
            d.admit(&claim(*k, "x"), 1);
            d.deny(k, 1).unwrap();
        }
        assert_eq!(d.denied.len(), DENIED_CAP);
        assert_eq!(d.denied[0].key, keys[3]);
    }
}
