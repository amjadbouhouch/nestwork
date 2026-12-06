//! This machine's Ed25519 identity key (0600) and its `nest:` fingerprint. Slice S5. High review.
//!
//! The key file is 32 raw secret bytes at [`Paths::identity_key`]. It is created
//! 0600 inside a 0700 home and written to a temp file first, then hard-linked into
//! place, so a reader never sees a half-written key and two creators cannot both win.
//!
//! The helpers in [`private_fs`] (private dir, private file read, atomic write) are
//! shared by `approvals` and free for other secret files (`known_peers.toml`).
//!
//! Known limit: file and dir owners are not compared to our uid (std has no
//! `getuid` without `unsafe`/`libc`). Mode bits and symlink checks still apply,
//! and a 0600/0700 path owned by another uid is not readable by us anyway.

use std::fmt;
use std::path::Path;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::TryRng;
use rand::rngs::SysRng;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::config::Paths;
use crate::error::{NestError, Result};

/// Length of an Ed25519 public key in bytes.
pub const PUBLIC_KEY_LEN: usize = 32;
/// Length of an Ed25519 signature in bytes.
pub const SIGNATURE_LEN: usize = 64;
/// Prefix of every fingerprint.
pub const FINGERPRINT_PREFIX: &str = "nest:";

/// Fill `buf` from the OS random source. Errors instead of panicking.
pub fn os_random(buf: &mut [u8]) -> Result<()> {
    SysRng
        .try_fill_bytes(buf)
        .map_err(|e| NestError::Io(std::io::Error::other(format!("OS random source: {e}"))))
}

/// This machine's long-term signing key. `Debug` shows the fingerprint only.
pub struct Identity {
    signing: SigningKey,
}

impl Identity {
    /// A fresh key from the OS random source. Not saved anywhere.
    pub fn generate() -> Result<Self> {
        let mut secret = [0u8; 32];
        os_random(&mut secret)?;
        let signing = SigningKey::from_bytes(&secret);
        secret.fill(0);
        Ok(Self { signing })
    }

    /// Load the key at `paths.identity_key()`, creating it (and a 0700 home)
    /// on first use. Blocking file I/O: call from `spawn_blocking` on a runtime.
    pub fn load_or_create(paths: &Paths) -> Result<Self> {
        private_fs::ensure_private_dir(paths.home())?;
        let path = paths.identity_key();
        match Self::load_file(&path) {
            Err(NestError::NotFound { .. }) => {}
            other => return other,
        }
        let id = Self::generate()?;
        let mut secret = id.signing.to_bytes();
        let created = private_fs::create_private_file_once(&path, &secret);
        secret.fill(0);
        match created {
            Ok(()) => Ok(id),
            // Another process created it between our load and create: use theirs.
            Err(NestError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Self::load_file(&path)
            }
            Err(e) => Err(e),
        }
    }

    /// Load an existing key; never creates one. Blocking file I/O.
    pub fn load(paths: &Paths) -> Result<Self> {
        private_fs::check_private_dir(paths.home())?;
        Self::load_file(&paths.identity_key())
    }

    fn load_file(path: &Path) -> Result<Self> {
        let mut bytes = private_fs::read_private_file(path, 32)?;
        if bytes.len() != 32 {
            bytes.fill(0);
            return Err(NestError::Config(format!(
                "identity key {} is corrupt (expected 32 bytes). Move it away to create a new \
                 identity; every peer must then approve this machine again",
                path.display()
            )));
        }
        let mut secret = [0u8; 32];
        secret.copy_from_slice(&bytes);
        bytes.fill(0);
        let signing = SigningKey::from_bytes(&secret);
        secret.fill(0);
        Ok(Self { signing })
    }

    pub fn public_key(&self) -> PublicKey {
        PublicKey(self.signing.verifying_key())
    }

    pub fn fingerprint(&self) -> String {
        self.public_key().fingerprint()
    }

    /// Ed25519 signature over `msg`.
    pub fn sign(&self, msg: &[u8]) -> [u8; SIGNATURE_LEN] {
        self.signing.sign(msg).to_bytes()
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

/// A validated Ed25519 public key (an engine's identity).
///
/// In TOML files it is stored as its fingerprint string; on the wire as 32 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey(VerifyingKey);

impl PublicKey {
    /// Parse 32 bytes; rejects encodings that are not a curve point.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let arr: &[u8; PUBLIC_KEY_LEN] = bytes
            .try_into()
            .map_err(|_| NestError::Protocol("public key must be 32 bytes".into()))?;
        VerifyingKey::from_bytes(arr)
            .map(Self)
            .map_err(|_| NestError::Protocol("invalid public key".into()))
    }

    pub fn to_bytes(&self) -> [u8; PUBLIC_KEY_LEN] {
        self.0.to_bytes()
    }

    /// `nest:` + the whole key in RFC 4648 base32 (no padding), groups of 4
    /// split by `-`: 13 groups. The full key is encoded (no hash, no
    /// truncation), so a fingerprint is the key itself and parses back.
    pub fn fingerprint(&self) -> String {
        let b32 = base32_encode(&self.to_bytes());
        let groups: Vec<&str> = b32
            .as_bytes()
            .chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect();
        format!("{FINGERPRINT_PREFIX}{}", groups.join("-"))
    }

    /// Parse a fingerprint (case-insensitive, `-` optional) back into the key.
    pub fn from_fingerprint(s: &str) -> Result<Self> {
        let bad = || NestError::Config("not a Nestwork fingerprint (expected nest:XXXX-…)".into());
        let t = s.trim();
        let rest = t
            .get(..FINGERPRINT_PREFIX.len())
            .filter(|p| p.eq_ignore_ascii_case(FINGERPRINT_PREFIX))
            .and_then(|_| t.get(FINGERPRINT_PREFIX.len()..))
            .ok_or_else(bad)?;
        let compact: String = rest.chars().filter(|c| *c != '-').collect();
        let bytes = base32_decode(&compact, PUBLIC_KEY_LEN).ok_or_else(bad)?;
        Self::from_bytes(&bytes).map_err(|_| bad())
    }

    /// Strict Ed25519 verification (rejects weak keys and malleable signatures).
    pub fn verify(&self, msg: &[u8], sig: &[u8]) -> bool {
        let Ok(arr) = <&[u8; SIGNATURE_LEN]>::try_from(sig) else {
            return false;
        };
        self.0
            .verify_strict(msg, &Signature::from_bytes(arr))
            .is_ok()
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.fingerprint())
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.fingerprint())
    }
}

impl Serialize for PublicKey {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.fingerprint())
    }
}

impl<'de> Deserialize<'de> for PublicKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::from_fingerprint(&s).map_err(serde::de::Error::custom)
    }
}

const B32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(5) * 8);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in data {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(B32[((acc >> bits) & 31) as usize]));
        }
        acc &= (1 << bits) - 1;
    }
    if bits > 0 {
        out.push(char::from(B32[((acc << (5 - bits)) & 31) as usize]));
    }
    out
}

/// Decode exactly `len` bytes; rejects wrong length, bad chars and non-zero
/// trailing bits, so every key has exactly one fingerprint.
fn base32_decode(s: &str, len: usize) -> Option<Vec<u8>> {
    if s.len() != (len * 8).div_ceil(5) {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = B32.iter().position(|&a| a == c.to_ascii_uppercase())? as u32;
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    (acc == 0 && out.len() == len).then_some(out)
}

/// Private-file helpers: 0700 dirs, 0600 files, no symlinks, atomic writes.
/// All blocking; call from `spawn_blocking` when on a runtime.
pub mod private_fs {
    use std::fs::{self, File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use super::os_random;
    use crate::error::{NestError, Result};

    /// Create `dir` 0700 if missing (missing parents too, also 0700), then check it.
    pub fn ensure_private_dir(dir: &Path) -> Result<()> {
        match fs::symlink_metadata(dir) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)?;
            }
            Err(e) => return Err(e.into()),
        }
        check_private_dir(dir)
    }

    /// `dir` must be a real directory (not a symlink) with no group/other bits.
    pub fn check_private_dir(dir: &Path) -> Result<()> {
        let meta = match fs::symlink_metadata(dir) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(NestError::NotFound {
                    path: dir.display().to_string(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() {
            return Err(NestError::Config(format!(
                "{} is a symlink; Nestwork refuses to keep secrets behind one. \
                 Replace it with a real directory (mode 700)",
                dir.display()
            )));
        }
        if !meta.is_dir() {
            return Err(NestError::Config(format!(
                "{} is not a directory",
                dir.display()
            )));
        }
        let mode = meta.mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(NestError::Config(format!(
                "{} has mode {mode:04o}; it must be private. Fix: chmod 700 '{}'",
                dir.display(),
                dir.display()
            )));
        }
        Ok(())
    }

    /// Read a private file of at most `max_len` bytes. Refuses symlinks,
    /// non-regular files and any group/other mode bit (with a `chmod` hint).
    /// Missing file → `NestError::NotFound`.
    pub fn read_private_file(path: &Path, max_len: u64) -> Result<Vec<u8>> {
        let not_found = || NestError::NotFound {
            path: path.display().to_string(),
        };
        match fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(NestError::Config(format!(
                    "{} is a symlink; Nestwork refuses to follow it for a secret file. \
                     Replace it with a regular file",
                    path.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_found()),
            Err(e) => return Err(e.into()),
        }
        let file = File::open(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => not_found(),
            _ => e.into(),
        })?;
        // Checks on the open handle, so they cover the file we actually read.
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(NestError::Config(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        let mode = meta.mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(NestError::Config(format!(
                "{} has mode {mode:04o}; it holds secrets and must be private. \
                 Fix: chmod 600 '{}'",
                path.display(),
                path.display()
            )));
        }
        if meta.len() > max_len {
            return Err(NestError::Config(format!(
                "{} is too large ({} bytes, max {max_len})",
                path.display(),
                meta.len()
            )));
        }
        let mut buf = Vec::with_capacity(meta.len() as usize);
        file.take(max_len + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > max_len {
            return Err(NestError::Config(format!(
                "{} grew while being read",
                path.display()
            )));
        }
        Ok(buf)
    }

    /// Write a new 0600 temp file next to `path` with `bytes`, fsynced.
    fn write_temp(path: &Path, bytes: &[u8]) -> Result<PathBuf> {
        let dir = path
            .parent()
            .ok_or_else(|| NestError::Config(format!("{} has no parent", path.display())))?;
        let name = path
            .file_name()
            .ok_or_else(|| NestError::Config(format!("{} has no file name", path.display())))?;
        let mut rnd = [0u8; 8];
        os_random(&mut rnd)?;
        let tmp = dir.join(format!(
            ".{}.tmp-{}-{}",
            name.to_string_lossy(),
            std::process::id(),
            u64::from_le_bytes(rnd)
        ));
        // create_new = O_CREAT|O_EXCL: never follows or reuses an existing path.
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let res = (|| -> std::io::Result<()> {
            // The umask can only remove bits, but make 0600 explicit anyway.
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
            f.write_all(bytes)?;
            f.sync_all()
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(tmp)
    }

    fn sync_dir(dir: &Path) {
        // Best effort: makes the rename durable on crash.
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }

    /// Atomically replace `path` with `bytes` (temp file + rename). The parent
    /// must already be a private dir. An existing symlink at `path` is refused
    /// (rename would replace the link, but its presence means tampering).
    pub fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
        if let Ok(m) = fs::symlink_metadata(path)
            && m.file_type().is_symlink()
        {
            return Err(NestError::Config(format!(
                "{} is a symlink; refusing to write a secret file through it",
                path.display()
            )));
        }
        let tmp = write_temp(path, bytes)?;
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        if let Some(dir) = path.parent() {
            sync_dir(dir);
        }
        Ok(())
    }

    /// Create `path` with `bytes` only if nothing exists there. The content
    /// appears all at once (temp file + hard link). `AlreadyExists` → Io error.
    pub fn create_private_file_once(path: &Path, bytes: &[u8]) -> Result<()> {
        let tmp = write_temp(path, bytes)?;
        let res = fs::hard_link(&tmp, path);
        let _ = fs::remove_file(&tmp);
        res?;
        if let Some(dir) = path.parent() {
            sync_dir(dir);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn home() -> (tempfile::TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("nest home")).unwrap();
        (tmp, paths)
    }

    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn create_then_load_same_key_with_private_modes() {
        let (_t, paths) = home();
        let a = Identity::load_or_create(&paths).unwrap();
        assert_eq!(mode(paths.home()), 0o700);
        assert_eq!(mode(&paths.identity_key()), 0o600);
        assert_eq!(std::fs::metadata(paths.identity_key()).unwrap().len(), 32);
        let b = Identity::load_or_create(&paths).unwrap();
        let c = Identity::load(&paths).unwrap();
        assert_eq!(a.public_key(), b.public_key());
        assert_eq!(a.public_key(), c.public_key());
        // No temp files left behind.
        assert_eq!(std::fs::read_dir(paths.home()).unwrap().count(), 1);
    }

    #[test]
    fn load_without_key_is_not_found() {
        let (_t, paths) = home();
        std::fs::create_dir(paths.home()).unwrap();
        std::fs::set_permissions(paths.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches!(
            Identity::load(&paths),
            Err(NestError::NotFound { .. })
        ));
    }

    #[test]
    fn identity_file_0644_is_refused_with_fix_hint() {
        let (_t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        std::fs::set_permissions(paths.identity_key(), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        for res in [Identity::load(&paths), Identity::load_or_create(&paths)] {
            let msg = res.unwrap_err().to_string();
            assert!(msg.contains("0644"), "{msg}");
            assert!(msg.contains("chmod 600"), "{msg}");
        }
    }

    #[test]
    fn identity_dir_symlink_is_refused() {
        let (t, paths) = home();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&real, paths.home()).unwrap();
        for res in [Identity::load(&paths), Identity::load_or_create(&paths)] {
            let msg = res.unwrap_err().to_string();
            assert!(msg.contains("symlink"), "{msg}");
        }
        // Nothing was written through the link.
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
    }

    #[test]
    fn identity_file_symlink_is_refused() {
        let (t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        let elsewhere = t.path().join("other.key");
        std::fs::rename(paths.identity_key(), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, paths.identity_key()).unwrap();
        let msg = Identity::load(&paths).unwrap_err().to_string();
        assert!(msg.contains("symlink"), "{msg}");
    }

    #[test]
    fn group_readable_home_is_refused() {
        let (_t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        std::fs::set_permissions(paths.home(), std::fs::Permissions::from_mode(0o750)).unwrap();
        let msg = Identity::load(&paths).unwrap_err().to_string();
        assert!(msg.contains("chmod 700"), "{msg}");
    }

    #[test]
    fn corrupt_key_is_refused() {
        let (_t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        std::fs::write(paths.identity_key(), b"short").unwrap();
        let msg = Identity::load(&paths).unwrap_err().to_string();
        assert!(msg.contains("corrupt"), "{msg}");
    }

    #[test]
    fn concurrent_creators_agree_on_one_key() {
        let (_t, paths) = home();
        let keys: Vec<PublicKey> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..8)
                .map(|_| s.spawn(|| Identity::load_or_create(&paths).unwrap().public_key()))
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(keys.windows(2).all(|w| w[0] == w[1]));
    }

    #[test]
    fn fingerprint_format_and_round_trip() {
        let id = Identity::generate().unwrap();
        let fp = id.fingerprint();
        assert!(fp.starts_with("nest:"));
        let groups: Vec<&str> = fp["nest:".len()..].split('-').collect();
        assert_eq!(groups.len(), 13);
        assert!(groups.iter().all(|g| g.len() == 4));
        assert_eq!(PublicKey::from_fingerprint(&fp).unwrap(), id.public_key());
        assert_eq!(
            PublicKey::from_fingerprint(&fp.to_lowercase().replace('-', "")).unwrap(),
            id.public_key()
        );
        assert!(PublicKey::from_fingerprint("nest:ABCD").is_err());
        assert!(PublicKey::from_fingerprint(&fp.replace("nest:", "ssh:")).is_err());
        // Non-canonical trailing bits are refused.
        // The last char holds 1 key bit + 4 zero bits; set a zero bit.
        let mut alt = fp.clone();
        let last = alt.pop().unwrap() as u8;
        let v = B32.iter().position(|&a| a == last).unwrap();
        alt.push(char::from(B32[v | 1]));
        assert!(PublicKey::from_fingerprint(&alt).is_err());
    }

    #[test]
    fn debug_does_not_show_secret() {
        let id = Identity::generate().unwrap();
        let dbg = format!("{id:?}");
        assert!(dbg.contains(&id.fingerprint()));
        assert!(!dbg.to_lowercase().contains("secret"));
    }

    #[test]
    fn sign_and_verify() {
        let id = Identity::generate().unwrap();
        let sig = id.sign(b"hello");
        assert!(id.public_key().verify(b"hello", &sig));
        assert!(!id.public_key().verify(b"hellp", &sig));
        assert!(!id.public_key().verify(b"hello", &sig[..63]));
        let other = Identity::generate().unwrap();
        assert!(!other.public_key().verify(b"hello", &sig));
    }
}
