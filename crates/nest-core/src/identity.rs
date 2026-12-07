//! This machine's Ed25519 identity key (0600) and its `nest:` fingerprint. Slice S5. High review.
//!
//! The key file is 32 raw secret bytes at [`Paths::identity_key`]. It is created
//! 0600 inside a 0700 home and written to a temp file first, then hard-linked into
//! place, so a reader never sees a half-written key and two creators cannot both win.
//!
//! The helpers in `private_fs` (private dir, private file read, atomic write) are
//! shared with `approvals` (crate-private; merged with S3's helpers later).
//!
//! Owners: every private dir and file must be owned by our uid (`rustix`'s
//! safe `getuid`, slice S6), besides the mode and symlink checks.

use std::fmt;
use std::path::Path;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::TryRng;
use rand::rngs::SysRng;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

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
            Ok(id) => {
                // A crash during the first create can leave a temp copy of
                // the key; creates sweep those, but with a key in place no
                // create runs again. The home dir was checked by the load.
                private_fs::sweep_stale_temps_of(&path);
                return Ok(id);
            }
            Err(e) => return Err(e),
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
/// On the wire it is 32 bytes. In TOML files it is the full key as
/// `ed25519:` + base32 (see [`PublicKey::to_key_string`]); the short
/// fingerprint is for people and cannot be turned back into a key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey(VerifyingKey);

/// Prefix of the full-key form stored in files.
const KEY_STRING_PREFIX: &str = "ed25519:";
/// Base32 characters of the fingerprint after `nest:` (100 bits of SHA-256).
pub const FINGERPRINT_CHARS: usize = 20;
/// Shortest fingerprint prefix accepted for lookups (after `nest:`).
pub const MIN_FINGERPRINT_PREFIX: usize = 8;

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

    /// `nest:` + the first 20 characters of RFC 4648 base32(SHA-256(key bytes)),
    /// in 5 groups of 4: `nest:XXXX-XXXX-XXXX-XXXX-XXXX` (100 bits).
    pub fn fingerprint(&self) -> String {
        let digest = Sha256::digest(self.to_bytes());
        let b32 = base32_encode(digest.as_slice());
        let groups: Vec<&str> = b32.as_bytes()[..FINGERPRINT_CHARS]
            .chunks(4)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect();
        format!("{FINGERPRINT_PREFIX}{}", groups.join("-"))
    }

    /// The 20 fingerprint characters without `nest:` and dashes.
    fn fingerprint_compact(&self) -> String {
        self.fingerprint()[FINGERPRINT_PREFIX.len()..].replace('-', "")
    }

    /// Does this key's fingerprint start with `prefix` (as normalized by
    /// [`normalize_fingerprint_prefix`])?
    pub fn matches_fingerprint_prefix(&self, normalized: &str) -> bool {
        self.fingerprint_compact().starts_with(normalized)
    }

    /// Full key for files: `ed25519:` + base32 of the 32 bytes (52 chars).
    pub(crate) fn to_key_string(self) -> String {
        format!("{KEY_STRING_PREFIX}{}", base32_encode(&self.to_bytes()))
    }

    pub(crate) fn from_key_string(s: &str) -> Result<Self> {
        let bad = || NestError::Config("bad engine key in file (expected ed25519:…)".into());
        let rest = s.strip_prefix(KEY_STRING_PREFIX).ok_or_else(bad)?;
        let bytes = base32_decode(rest, PUBLIC_KEY_LEN).ok_or_else(bad)?;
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

/// Normalize user input naming a fingerprint: optional `nest:` (any case),
/// dashes and spaces dropped, upper-cased. Must be 8–20 base32 characters.
pub fn normalize_fingerprint_prefix(input: &str) -> Result<String> {
    let t = input.trim();
    let rest = match t.get(..FINGERPRINT_PREFIX.len()) {
        Some(p) if p.eq_ignore_ascii_case(FINGERPRINT_PREFIX) => &t[FINGERPRINT_PREFIX.len()..],
        _ => t,
    };
    let compact: String = rest
        .chars()
        .filter(|c| *c != '-' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if compact.len() < MIN_FINGERPRINT_PREFIX
        || compact.len() > FINGERPRINT_CHARS
        || !compact.bytes().all(|b| B32.contains(&b))
    {
        return Err(NestError::Config(format!(
            "not a Nestwork fingerprint: give nest:XXXX-XXXX-… with at least \
             {MIN_FINGERPRINT_PREFIX} characters after nest:"
        )));
    }
    Ok(compact)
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
        s.serialize_str(&self.to_key_string())
    }
}

impl<'de> Deserialize<'de> for PublicKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::from_key_string(&s).map_err(serde::de::Error::custom)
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
/// trailing bits, so every key has exactly one string form.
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
///
/// Symlinks: every open uses `O_NOFOLLOW`, and the (dev, ino) of what was
/// opened must equal what `symlink_metadata` saw just before, so swapping a
/// link in between is refused. The parent dir is checked before and after a
/// read. Without `openat` (no libc) a dir swapped and swapped back between
/// those checks is not detected; that needs write access to the dir above
/// the 0700 home, i.e. the same user.
pub(crate) mod private_fs {
    use std::fs::{self, File, Metadata, OpenOptions};
    use std::io::{Read, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use super::os_random;
    use crate::error::{NestError, Result};

    /// `O_NOFOLLOW` (std has no constant without libc): the open fails on a symlink.
    pub(crate) fn o_nofollow() -> i32 {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            0x0100
        }
        #[cfg(target_os = "linux")]
        {
            if cfg!(any(
                target_arch = "arm",
                target_arch = "aarch64",
                target_arch = "powerpc",
                target_arch = "powerpc64"
            )) {
                0o100000
            } else if cfg!(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_arch = "sparc",
                target_arch = "sparc64"
            )) {
                0x20000
            } else {
                // x86, x86_64, riscv, loongarch, s390x (asm-generic).
                0o400000
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "linux")))]
        {
            // Unknown OS: no flag; the (dev, ino) comparison still applies.
            0
        }
    }

    /// Our real uid (safe wrapper; no `unsafe` in our code).
    pub(crate) fn current_uid() -> u32 {
        rustix::process::getuid().as_raw()
    }

    fn not_owned(path: &Path, owner: u32, uid: u32) -> NestError {
        NestError::Config(format!(
            "{} is owned by uid {owner}, not by you (uid {uid}); Nestwork refuses to use it",
            path.display()
        ))
    }

    /// Identity of a file system object.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct FileId {
        dev: u64,
        ino: u64,
    }

    impl FileId {
        pub(crate) fn of(m: &Metadata) -> Self {
            Self {
                dev: m.dev(),
                ino: m.ino(),
            }
        }
    }

    fn symlink_refused(path: &Path) -> NestError {
        NestError::Config(format!(
            "{} is a symlink; Nestwork refuses to follow one to a secret. \
             Replace it with the real file or directory",
            path.display()
        ))
    }

    /// Which directory a check is about, for the fix hint.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum DirKind {
        /// The Nestwork home (`NEST_HOME` can point at the real path).
        Home,
        /// A dir Nestwork makes inside the home (`run/`): `NEST_HOME` does
        /// not move it, and Nestwork creates it again once the link is gone.
        Sub,
    }

    fn dir_symlink_refused(dir: &Path, kind: DirKind) -> NestError {
        let fix = match kind {
            DirKind::Home => {
                "Replace it with a real directory (mode 700), or set NEST_HOME to the real path"
            }
            DirKind::Sub => {
                "Remove the link (its target is not touched); Nestwork creates a private \
                 directory there again"
            }
        };
        NestError::Config(format!(
            "{} is a symlink; Nestwork refuses a symlinked directory for its secrets. {fix}",
            dir.display()
        ))
    }

    fn changed(path: &Path) -> NestError {
        NestError::Config(format!(
            "{} changed while it was being opened; try again",
            path.display()
        ))
    }

    /// Open `path` read-only without following a symlink, and make sure it is
    /// the object `pre` (from `symlink_metadata`) described.
    pub(crate) fn open_checked(path: &Path, pre: &Metadata) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(o_nofollow())
            .open(path)
            .map_err(|e| match fs::symlink_metadata(path) {
                Ok(m) if m.file_type().is_symlink() => symlink_refused(path),
                Err(e2) if e2.kind() == std::io::ErrorKind::NotFound => changed(path),
                _ => NestError::Io(e),
            })?;
        if FileId::of(&file.metadata()?) != FileId::of(pre) {
            return Err(changed(path));
        }
        Ok(file)
    }

    /// Create `dir` 0700 if missing (missing parents too, also 0700), then check it.
    pub(crate) fn ensure_private_dir(dir: &Path) -> Result<()> {
        ensure_private_dir_owned(dir, current_uid())
    }

    /// [`ensure_private_dir`] with the owner uid given (tests simulate another uid).
    pub(crate) fn ensure_private_dir_owned(dir: &Path, uid: u32) -> Result<()> {
        ensure_dir(dir, uid, DirKind::Home)
    }

    /// [`ensure_private_dir_owned`] for a dir inside the home (`run/`): the
    /// same checks, with a fix hint that fits it.
    pub(crate) fn ensure_private_subdir_owned(dir: &Path, uid: u32) -> Result<()> {
        ensure_dir(dir, uid, DirKind::Sub)
    }

    fn ensure_dir(dir: &Path, uid: u32, kind: DirKind) -> Result<()> {
        match fs::symlink_metadata(dir) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)
                {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e.into()),
        }
        check_dir(dir, uid, kind).map(|_| ())
    }

    /// `dir` must be a real directory (not a symlink) owned by us with no
    /// group/other bits. Returns its identity for a later "still the same dir" check.
    pub(crate) fn check_private_dir(dir: &Path) -> Result<FileId> {
        check_private_dir_owned(dir, current_uid())
    }

    /// [`check_private_dir`] with the owner uid given (tests simulate another uid).
    pub(crate) fn check_private_dir_owned(dir: &Path, uid: u32) -> Result<FileId> {
        check_dir(dir, uid, DirKind::Home)
    }

    /// [`check_private_dir`] for a dir inside the home (`run/`).
    pub(crate) fn check_private_subdir(dir: &Path) -> Result<FileId> {
        check_dir(dir, current_uid(), DirKind::Sub)
    }

    fn check_dir(dir: &Path, uid: u32, kind: DirKind) -> Result<FileId> {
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
            return Err(dir_symlink_refused(dir, kind));
        }
        if !meta.is_dir() {
            return Err(NestError::Config(format!(
                "{} is not a directory",
                dir.display()
            )));
        }
        if meta.uid() != uid {
            return Err(not_owned(dir, meta.uid(), uid));
        }
        let mode = meta.mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(NestError::Config(format!(
                "{} has mode {mode:04o}; it must be private. Fix: chmod 700 '{}'",
                dir.display(),
                dir.display()
            )));
        }
        // The dir itself, opened without following links, must be the one checked.
        open_checked(dir, &meta)?;
        Ok(FileId::of(&meta))
    }

    fn parent_of(path: &Path) -> Result<&Path> {
        path.parent()
            .ok_or_else(|| NestError::Config(format!("{} has no parent", path.display())))
    }

    /// Read a private file of at most `max_len` bytes. Its dir must pass
    /// [`check_private_dir`]; the file must not be a symlink (checked before
    /// and at open), must be regular, and must have no group/other mode bit
    /// (error has a `chmod` hint). Missing file or dir → `NestError::NotFound`.
    pub(crate) fn read_private_file(path: &Path, max_len: u64) -> Result<Vec<u8>> {
        let dir = parent_of(path)?;
        let dir_id = check_private_dir(dir)?;
        let pre = match fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => return Err(symlink_refused(path)),
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(NestError::NotFound {
                    path: path.display().to_string(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        // Refuse non-regular files before opening: opening a FIFO would block.
        if !pre.is_file() {
            return Err(NestError::Config(format!(
                "{} is not a regular file; remove it",
                path.display()
            )));
        }
        let file = open_checked(path, &pre)?;
        // Checks on the open handle, so they cover the file we actually read.
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(NestError::Config(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        if meta.uid() != current_uid() {
            return Err(not_owned(path, meta.uid(), current_uid()));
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
        // The dir we read through must still be the one we checked.
        match fs::symlink_metadata(dir) {
            Ok(m) if !m.file_type().is_symlink() && FileId::of(&m) == dir_id => Ok(buf),
            _ => {
                buf.fill(0);
                Err(changed(dir))
            }
        }
    }

    /// A temp file of ours older than this is left over from a crash.
    const STALE_TEMP_AGE: std::time::Duration = std::time::Duration::from_secs(60);

    /// Most directory entries looked at when sweeping stale temp files.
    const MAX_SWEEP_ENTRIES: usize = 4096;

    /// Prefix of the temp files [`write_temp`] makes for `name`.
    fn temp_prefix(name: &std::ffi::OsStr) -> String {
        format!(".{}.tmp-", name.to_string_lossy())
    }

    /// Remove temp files a crashed writer of `name` left in `dir`: same
    /// prefix, a regular file (not a symlink) owned by us, last changed more
    /// than [`STALE_TEMP_AGE`] ago. A live writer finishes within seconds,
    /// so its temp file is never that old. Best effort: errors are ignored.
    fn sweep_stale_temps(dir: &Path, name: &std::ffi::OsStr) {
        let prefix = temp_prefix(name);
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let uid = current_uid();
        for entry in entries.take(MAX_SWEEP_ENTRIES).flatten() {
            if !entry.file_name().to_string_lossy().starts_with(&prefix) {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let old = meta
                .modified()
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_some_and(|age| age > STALE_TEMP_AGE);
            if meta.file_type().is_file() && meta.uid() == uid && old {
                let _ = fs::remove_file(&path);
            }
        }
    }

    /// [`sweep_stale_temps`] for the temp files of `path`.
    pub(crate) fn sweep_stale_temps_of(path: &Path) {
        if let (Ok(dir), Some(name)) = (parent_of(path), path.file_name()) {
            sweep_stale_temps(dir, name);
        }
    }

    /// Write a new 0600 temp file next to `path` with `bytes`, fsynced.
    /// Returns its path and metadata (rename keeps dev, ino, len and mtime).
    /// Removes stale temp files of `path` first ([`sweep_stale_temps`]).
    fn write_temp(path: &Path, bytes: &[u8]) -> Result<(PathBuf, Metadata)> {
        let dir = parent_of(path)?;
        let name = path
            .file_name()
            .ok_or_else(|| NestError::Config(format!("{} has no file name", path.display())))?;
        sweep_stale_temps(dir, name);
        let mut rnd = [0u8; 8];
        os_random(&mut rnd)?;
        let tmp = dir.join(format!(
            "{}{}-{}",
            temp_prefix(name),
            std::process::id(),
            u64::from_le_bytes(rnd)
        ));
        // create_new = O_CREAT|O_EXCL: never follows or reuses an existing path.
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(o_nofollow())
            .open(&tmp)?;
        let res = (|| -> std::io::Result<Metadata> {
            // The umask can only remove bits, but make 0600 explicit anyway.
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
            f.write_all(bytes)?;
            f.sync_all()?;
            f.metadata()
        })();
        match res {
            Ok(meta) => Ok((tmp, meta)),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e.into())
            }
        }
    }

    /// fsync `dir`, so a rename or link in it survives a crash. An error is
    /// returned (the new file may already be in place): the caller must not
    /// report a secret as safely stored when that is unknown.
    fn sync_dir(dir: &Path) -> Result<()> {
        File::open(dir).and_then(|d| d.sync_all()).map_err(|e| {
            NestError::Io(std::io::Error::new(
                e.kind(),
                format!(
                    "cannot sync {}: {e}. The change may already be saved, \
                     but it may not survive a crash",
                    dir.display()
                ),
            ))
        })
    }

    /// Atomically replace `path` with `bytes` (temp file + rename). The parent
    /// must already be a private dir. An existing symlink at `path` is refused
    /// (rename would replace the link, but its presence means tampering).
    /// Returns the metadata of the file now at `path`.
    pub(crate) fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<Metadata> {
        if let Ok(m) = fs::symlink_metadata(path)
            && m.file_type().is_symlink()
        {
            return Err(symlink_refused(path));
        }
        let (tmp, meta) = write_temp(path, bytes)?;
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
        sync_dir(parent_of(path)?)?;
        Ok(meta)
    }

    /// Open (creating if missing) a 0600 lock file that holds no data. Refuses
    /// a symlink (`O_NOFOLLOW`), anything but a regular file (checked before
    /// opening, so a FIFO cannot block us), and a file owned by another uid.
    /// The parent must already be a private dir.
    pub(crate) fn open_lock_file(path: &Path) -> Result<File> {
        match fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => return Err(symlink_refused(path)),
            Ok(m) if !m.is_file() => {
                return Err(NestError::Config(format!(
                    "{} is not a regular file; remove it",
                    path.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(o_nofollow())
            .open(path)
            .map_err(|e| match fs::symlink_metadata(path) {
                Ok(m) if m.file_type().is_symlink() => symlink_refused(path),
                _ => NestError::Io(e),
            })?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(NestError::Config(format!(
                "{} is not a regular file; remove it",
                path.display()
            )));
        }
        let uid = current_uid();
        if meta.uid() != uid {
            return Err(not_owned(path, meta.uid(), uid));
        }
        if meta.mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        Ok(file)
    }

    /// Take an exclusive lock on `file`, waiting at most `timeout`
    /// (`NestError::Timeout` after). Blocking: call from `spawn_blocking`.
    pub(crate) fn lock_exclusive(
        file: &File,
        what: &str,
        timeout: std::time::Duration,
    ) -> Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(()),
                Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(NestError::Timeout {
                        op: format!("waiting for {what}"),
                        after: timeout,
                    });
                }
                Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    }

    /// Create `path` with `bytes` only if nothing exists there. The content
    /// appears all at once (temp file + hard link). `AlreadyExists` → Io error.
    pub(crate) fn create_private_file_once(path: &Path, bytes: &[u8]) -> Result<()> {
        let (tmp, _) = write_temp(path, bytes)?;
        let res = fs::hard_link(&tmp, path);
        let _ = fs::remove_file(&tmp);
        res?;
        sync_dir(parent_of(path)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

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
            assert!(msg.contains("or set NEST_HOME to the real path"), "{msg}");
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
    fn fingerprint_is_short_sha256_base32() {
        let id = Identity::generate().unwrap();
        let fp = id.fingerprint();
        let body = fp.strip_prefix("nest:").unwrap();
        let groups: Vec<&str> = body.split('-').collect();
        assert_eq!(groups.len(), 5);
        assert!(groups.iter().all(|g| g.len() == 4));
        // Matches an independent computation: base32(SHA-256(key))[..20].
        let digest = Sha256::digest(id.public_key().to_bytes());
        assert_eq!(
            body.replace('-', ""),
            &base32_encode(digest.as_slice())[..20]
        );
        // Known vector (python: base32(sha256(bytes(32)))[:20]).
        assert_eq!(
            &base32_encode(Sha256::digest([0u8; 32]).as_slice())[..20],
            "MZUHVLPYMK6XO3EPYGFY"
        );
    }

    #[test]
    fn fingerprint_prefix_normalization() {
        let id = Identity::generate().unwrap();
        let fp = id.fingerprint();
        let full = normalize_fingerprint_prefix(&fp).unwrap();
        assert_eq!(full.len(), 20);
        assert!(id.public_key().matches_fingerprint_prefix(&full));
        let short = normalize_fingerprint_prefix(&fp.to_lowercase()[..14]).unwrap();
        assert_eq!(short.len(), 8);
        assert!(id.public_key().matches_fingerprint_prefix(&short));
        // Without `nest:` is fine too.
        assert_eq!(normalize_fingerprint_prefix(&fp[5..]).unwrap(), full);
        assert!(
            normalize_fingerprint_prefix("nest:ABCD-EFG").is_err(),
            "too short"
        );
        assert!(
            normalize_fingerprint_prefix("nest:ABCD-EFG1").is_err(),
            "not base32"
        );
        assert!(
            normalize_fingerprint_prefix(&format!("{fp}A")).is_err(),
            "too long"
        );
    }

    #[test]
    fn key_string_round_trips_and_rejects_garbage() {
        let k = Identity::generate().unwrap().public_key();
        let s = k.to_key_string();
        assert!(s.starts_with("ed25519:"));
        assert_eq!(PublicKey::from_key_string(&s).unwrap(), k);
        assert!(PublicKey::from_key_string(&k.fingerprint()).is_err());
        assert!(PublicKey::from_key_string("ed25519:AAAA").is_err());
        // Non-canonical trailing bits are refused: one string per key.
        let mut alt = s.clone();
        let last = alt.pop().unwrap() as u8;
        let v = B32.iter().position(|&a| a == last).unwrap();
        alt.push(char::from(B32[v | 1]));
        assert!(PublicKey::from_key_string(&alt).is_err());
    }

    #[test]
    fn symlink_swapped_in_before_open_is_refused() {
        use std::os::unix::fs::OpenOptionsExt;
        let (t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        let path = paths.identity_key();
        // The reader's lstat saw the real key file …
        let pre = std::fs::symlink_metadata(&path).unwrap();
        // … then the path is swapped for a link to another 0600 file.
        let other = t.path().join("other.key");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&other)
            .unwrap()
            .write_all(&[7u8; 32])
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&other, &path).unwrap();
        let msg = private_fs::open_checked(&path, &pre)
            .unwrap_err()
            .to_string();
        assert!(msg.contains("symlink"), "{msg}");
    }

    #[test]
    fn file_replaced_before_open_is_refused() {
        let (t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        let path = paths.identity_key();
        let pre = std::fs::symlink_metadata(&path).unwrap();
        let other = t.path().join("other.key");
        std::fs::write(&other, [7u8; 32]).unwrap();
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(&other, &path).unwrap();
        let msg = private_fs::open_checked(&path, &pre)
            .unwrap_err()
            .to_string();
        assert!(msg.contains("changed"), "{msg}");
    }

    #[test]
    fn o_nofollow_refuses_a_symlink_on_open() {
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("t");
        std::fs::write(&target, "x").unwrap();
        let link = tmp.path().join("l");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(private_fs::o_nofollow())
            .open(&link)
            .unwrap_err();
        // ELOOP on both macOS and Linux: the flag value is right for this target.
        assert_eq!(
            err.raw_os_error(),
            Some(if cfg!(target_os = "macos") { 62 } else { 40 })
        );
    }

    /// Tests cannot chown, so the expected owner is changed instead.
    #[test]
    fn private_dir_owned_by_another_uid_is_refused() {
        let (_t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        let me = private_fs::current_uid();
        assert_eq!(std::fs::metadata(paths.home()).unwrap().uid(), me);
        private_fs::check_private_dir_owned(paths.home(), me).unwrap();
        let msg = private_fs::check_private_dir_owned(paths.home(), me + 1)
            .unwrap_err()
            .to_string();
        assert!(msg.contains(&format!("owned by uid {me}")), "{msg}");
        assert!(msg.contains(&format!("uid {}", me + 1)), "{msg}");
    }

    #[test]
    fn lock_file_is_0600_and_refuses_symlink_and_fifo_like_paths() {
        let (t, paths) = home();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        let lock = paths.home().join("x.lock");
        let f = private_fs::open_lock_file(&lock).unwrap();
        assert_eq!(mode(&lock), 0o600);
        private_fs::lock_exclusive(&f, "x", std::time::Duration::from_secs(1)).unwrap();
        // A second handle (as another process would) times out.
        let g = private_fs::open_lock_file(&lock).unwrap();
        let err =
            private_fs::lock_exclusive(&g, "x", std::time::Duration::from_millis(50)).unwrap_err();
        assert!(matches!(err, NestError::Timeout { .. }), "{err}");
        drop(f);
        private_fs::lock_exclusive(&g, "x", std::time::Duration::from_secs(1)).unwrap();
        // A symlink or a directory at the path is refused.
        let link = paths.home().join("l.lock");
        std::os::unix::fs::symlink(t.path().join("target"), &link).unwrap();
        assert!(
            private_fs::open_lock_file(&link)
                .unwrap_err()
                .to_string()
                .contains("symlink")
        );
        assert!(!t.path().join("target").exists());
        let dir = paths.home().join("d.lock");
        std::fs::create_dir(&dir).unwrap();
        assert!(private_fs::open_lock_file(&dir).is_err());
    }

    /// A crash during the first create can leave a temp copy of the key next
    /// to identity.key; loading the key removes old ones of ours (NW-17c),
    /// with the same rules as a write: a fresh one, another file's, a
    /// symlink and another dir are left alone.
    #[test]
    fn stale_identity_temp_files_are_swept_at_load() {
        let (t, paths) = home();
        let id = Identity::load_or_create(&paths).unwrap();
        let old_at = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        let make = |name: &str, age: Option<std::time::SystemTime>| {
            let p = paths.home().join(name);
            let f = std::fs::File::create(&p).unwrap();
            if let Some(t) = age {
                f.set_modified(t).unwrap();
            }
            p
        };
        let stale = make(".identity.key.tmp-1-2", Some(old_at));
        let fresh = make(".identity.key.tmp-3-4", None);
        let other = make(".approvals.toml.tmp-1-2", Some(old_at));
        let outside = t.path().join("outside");
        std::fs::write(&outside, "x").unwrap();
        let link = paths.home().join(".identity.key.tmp-5-6");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let again = Identity::load_or_create(&paths).unwrap();
        assert_eq!(again.public_key(), id.public_key());
        assert!(!stale.exists(), "stale temp copy of the key kept");
        assert!(fresh.exists(), "a live writer's temp file was removed");
        assert!(other.exists() && outside.exists());
        assert!(std::fs::symlink_metadata(&link).is_ok());
        assert_eq!(mode(paths.home()), 0o700);
        assert_eq!(mode(&paths.identity_key()), 0o600);
    }

    /// A refused home (symlink) is not swept: the load fails first.
    #[test]
    fn identity_temp_files_behind_a_symlinked_home_are_not_swept() {
        let (t, paths) = home();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&real, paths.home()).unwrap();
        let stale = real.join(".identity.key.tmp-1-2");
        let f = std::fs::File::create(&stale).unwrap();
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(600))
            .unwrap();
        assert!(Identity::load_or_create(&paths).is_err());
        assert!(stale.exists());
    }

    /// A crash between writing the temp file and the rename leaves it
    /// behind; the next write of the same file removes old ones of ours.
    #[test]
    fn stale_temp_files_are_swept_on_the_next_write() {
        let (_t, paths) = home();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        let target = paths.home().join("known_peers.toml");
        let old_at = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        let make = |name: &str, age: Option<std::time::SystemTime>| {
            let p = paths.home().join(name);
            let f = std::fs::File::create(&p).unwrap();
            if let Some(t) = age {
                f.set_modified(t).unwrap();
            }
            p
        };
        let stale = make(".known_peers.toml.tmp-1-2", Some(old_at));
        let fresh = make(".known_peers.toml.tmp-3-4", None);
        let other = make(".approvals.toml.tmp-1-2", Some(old_at));
        let unrelated = make("notes.txt", Some(old_at));
        // An old symlink with the prefix is left alone (not a regular file).
        let link = paths.home().join(".known_peers.toml.tmp-5-6");
        std::os::unix::fs::symlink(&unrelated, &link).unwrap();

        private_fs::write_private_file_atomic(&target, b"x = 1\n").unwrap();
        assert!(!stale.exists(), "stale temp file kept");
        assert!(fresh.exists(), "a live writer's temp file was removed");
        assert!(other.exists() && unrelated.exists());
        assert!(std::fs::symlink_metadata(&link).is_ok());
        assert_eq!(std::fs::read(&target).unwrap(), b"x = 1\n");
    }

    /// The dir fsync after the rename is reported, not ignored. A dir we can
    /// write but not read makes `open(dir)` fail (root reads it anyway).
    #[test]
    fn failed_dir_sync_after_rename_is_an_error() {
        if private_fs::current_uid() == 0 {
            eprintln!("skipped: root can open any dir");
            return;
        }
        let (_t, paths) = home();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        let target = paths.home().join("f");
        std::fs::set_permissions(paths.home(), std::fs::Permissions::from_mode(0o300)).unwrap();
        let res = private_fs::write_private_file_atomic(&target, b"x");
        std::fs::set_permissions(paths.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let msg = res.unwrap_err().to_string();
        assert!(msg.contains("cannot sync"), "{msg}");
        assert!(msg.contains("may already be saved"), "{msg}");
        // It was: the rename happened before the failed sync.
        assert_eq!(std::fs::read(&target).unwrap(), b"x");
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
