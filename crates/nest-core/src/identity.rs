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
//! safe `getuid`, slice S6), besides the mode and symlink checks. Windows has
//! no modes or uids: a protected DACL owned by our SID instead, inside the
//! profile boundary (see `private_fs`; slice X-W6).

use std::fmt;
use std::path::Path;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::TryRng;
use rand::rngs::SysRng;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::config::Paths;
use crate::error::{NestError, Result};

/// Windows security descriptors as plain data: parse, judge, build (X-W6).
/// Pure Rust, tested on every OS; used by `private_fs` on Windows only.
#[cfg(any(windows, test))]
mod acl;
/// The Windows calls behind it: the second `unsafe` exception (AGENTS.md).
#[cfg(windows)]
mod winacl;

/// Free bytes for this user on the volume of the existing directory `dir`
/// (Windows; F-2's free-space check, `ray::receive`).
#[cfg(windows)]
pub(crate) fn volume_free_bytes(dir: &std::path::Path) -> std::io::Result<u64> {
    winacl::free_bytes(dir)
}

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
///
/// Windows (plan-xplat §2.3; decision Q3 = C in X-W0, then A in X-W6):
/// - Permissions: the twin of 0700/0600 is an explicit, protected (not
///   inherited) DACL owned by the user's SID that grants access to that SID
///   and LocalSystem only (`identity/acl.rs` has the rule and why
///   Administrators are left out). Dirs and files are created with it as
///   their security attributes (`identity/winacl.rs`), so they never exist
///   with other permissions, not even for a moment. Opening a private dir or
///   file reads the owner and DACL from the open handle and refuses another
///   owner, an inheriting DACL or any grant to another SID, with an `icacls`
///   fix (recursive for a dir: one command repairs a home made by a build
///   before X-W6, whose entries are all inherited; a file inside given
///   access directly is named on the next run with its own fix). Another
///   owner's fix needs a terminal opened as Administrator. Nothing is
///   tightened in place: a secret that was open to others may have been
///   read or replaced, so the user decides.
/// - A dir's ACEs are inheritable (`(OI)(CI)`), so a file another program
///   creates in the home without a descriptor is private too, in a home
///   Nestwork created or repaired with the printed fix. Nestwork's own
///   files never rely on that: each is created with its own descriptor.
/// - Paths given to Windows directly are absolute and passed in verbatim
///   form (`\\?\`), so long homes work as they do through std.
/// - Boundary: every private dir must also be inside the user's profile
///   (`%USERPROFILE%`, [`std::env::home_dir`]). No component between the
///   profile and the dir may be a reparse point (symlink, junction or any
///   other kind), checked with no-follow opens.
/// - Opens use `FILE_FLAG_OPEN_REPARSE_POINT`, so a reparse point is opened
///   itself, never followed, and is then refused by its attributes.
/// - "Same object" uses the volume serial number and file index of an open
///   handle (`same-file`); both handles stay open while they are compared,
///   as the index is stable only then. So [`Pre`] holds a handle.
/// - No directory fsync after a rename: Windows has no such call for a
///   directory handle; NTFS journals the rename itself.
pub(crate) mod private_fs {
    use std::fs::{self, File, Metadata, OpenOptions};
    use std::io::{Read, Write};
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    #[cfg(windows)]
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    #[cfg(windows)]
    use super::acl::{self, ObjectKind, Sid};
    use super::os_random;
    #[cfg(windows)]
    use super::winacl;
    use crate::error::{NestError, Result};

    /// `O_NOFOLLOW` (std has no constant without libc): the open fails on a symlink.
    #[cfg(unix)]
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

    /// `FILE_FLAG_OPEN_REPARSE_POINT` (winbase.h): open a reparse point
    /// itself instead of what it points to.
    #[cfg(windows)]
    pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    /// `FILE_FLAG_BACKUP_SEMANTICS` (winbase.h): needed to open a directory.
    #[cfg(windows)]
    pub(crate) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    /// `FILE_ATTRIBUTE_REPARSE_POINT` (winnt.h).
    #[cfg(windows)]
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    /// Our real uid (safe wrapper; no `unsafe` in our code).
    #[cfg(unix)]
    pub(crate) fn current_uid() -> u32 {
        rustix::process::getuid().as_raw()
    }

    /// Who private dirs must belong to. Unix: a uid (tests pass another one
    /// to simulate a foreign owner).
    #[cfg(unix)]
    pub(crate) type Owner = u32;

    /// Who private dirs must belong to. Windows: always the account running
    /// Nestwork, i.e. its token's user SID ([`current_sid`]); tests check
    /// another owner through [`check_acl_for`].
    #[cfg(windows)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct Owner;

    /// The account running Nestwork.
    pub(crate) fn current_owner() -> Owner {
        #[cfg(unix)]
        {
            current_uid()
        }
        #[cfg(windows)]
        {
            Owner
        }
    }

    /// The SID of the account running Nestwork (read once per process from
    /// its token, which does not change).
    #[cfg(windows)]
    pub(crate) fn current_sid() -> Result<&'static Sid> {
        static ME: std::sync::OnceLock<Sid> = std::sync::OnceLock::new();
        if let Some(me) = ME.get() {
            return Ok(me);
        }
        let me = winacl::current_user_sid().map_err(|e| {
            NestError::Io(std::io::Error::new(
                e.kind(),
                format!("cannot read your Windows account (SID) from the process token: {e}"),
            ))
        })?;
        Ok(ME.get_or_init(|| me))
    }

    /// The descriptor Nestwork creates its dirs or files with (module docs).
    #[cfg(windows)]
    fn private_descriptor(kind: ObjectKind) -> Result<acl::PrivateDescriptor> {
        Ok(acl::private_descriptor(current_sid()?, kind))
    }

    /// Refuse `file` (opened from `path`) unless its owner and DACL are
    /// private for the current account (module docs). Reads the open
    /// handle, so it judges exactly the object that was opened.
    #[cfg(windows)]
    fn check_acl(file: &File, path: &Path, kind: ObjectKind) -> Result<()> {
        check_acl_for(file, path, kind, current_sid()?)
    }

    /// [`check_acl`] for the account `me` (tests pass another SID to
    /// simulate a foreign owner, as the Unix tests pass another uid).
    #[cfg(windows)]
    pub(crate) fn check_acl_for(
        file: &File,
        path: &Path,
        kind: ObjectKind,
        me: &Sid,
    ) -> Result<()> {
        let bytes = winacl::descriptor_of(file).map_err(|e| {
            NestError::Io(std::io::Error::new(
                e.kind(),
                format!("cannot read the permissions of {}: {e}", path.display()),
            ))
        })?;
        let info = acl::parse_descriptor(&bytes).map_err(|e| {
            NestError::Config(format!(
                "{}: {e}; Nestwork refuses to use it",
                path.display()
            ))
        })?;
        match acl::refusal_message(path, kind, me, &acl::judge(&info, me)) {
            None => Ok(()),
            Some(msg) => Err(NestError::Config(msg)),
        }
    }

    /// Create `dir` and any missing parents with the private descriptor
    /// (like `mkdir -p -m 700`). Something created there meanwhile is fine:
    /// the caller checks the dir after.
    #[cfg(windows)]
    fn create_private_dirs(dir: &Path) -> Result<()> {
        let sd = private_descriptor(ObjectKind::Dir)?;
        let missing: Vec<&Path> = dir
            .ancestors()
            .filter(|p| !p.as_os_str().is_empty())
            .take_while(|p| {
                matches!(fs::symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            })
            .collect();
        for step in missing.iter().rev() {
            match winacl::create_dir(step, &sd) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    fn not_owned(path: &Path, owner: u32, uid: u32) -> NestError {
        NestError::Config(format!(
            "{} is owned by uid {owner}, not by you (uid {uid}); Nestwork refuses to use it",
            path.display()
        ))
    }

    /// Identity of a file system object: (dev, ino).
    #[cfg(unix)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct FileId {
        dev: u64,
        ino: u64,
    }

    #[cfg(unix)]
    impl FileId {
        pub(crate) fn of(m: &Metadata) -> Self {
            Self {
                dev: m.dev(),
                ino: m.ino(),
            }
        }

        fn of_file(file: &File) -> std::io::Result<Self> {
            Ok(Self::of(&file.metadata()?))
        }
    }

    /// Identity of a file system object: volume serial and file index of an
    /// open handle, kept open so the index stays valid (module docs).
    #[cfg(windows)]
    #[derive(Debug, PartialEq, Eq)]
    pub(crate) struct FileId(same_file::Handle);

    #[cfg(windows)]
    impl FileId {
        fn of_file(file: &File) -> std::io::Result<Self> {
            same_file::Handle::from_file(file.try_clone()?).map(Self)
        }
    }

    /// What a path is right now, without following it: its metadata and its
    /// identity, taken together. [`open_same_object_unchecked`] then opens only that object.
    #[derive(Debug)]
    pub(crate) struct Pre {
        meta: Metadata,
        id: FileId,
    }

    /// [`Pre`] of `path` (`lstat` on Unix; a no-follow, no-access open on
    /// Windows). `NotFound` when nothing is there.
    pub(crate) fn lstat(path: &Path) -> std::io::Result<Pre> {
        #[cfg(unix)]
        {
            let meta = fs::symlink_metadata(path)?;
            let id = FileId::of(&meta);
            Ok(Pre { meta, id })
        }
        #[cfg(windows)]
        {
            // Access 0: attributes and identity only; works on dirs (backup
            // semantics) and does not block on another process's open.
            let file = OpenOptions::new()
                .access_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)?;
            let meta = file.metadata()?;
            let id = same_file::Handle::from_file(file).map(FileId)?;
            Ok(Pre { meta, id })
        }
    }

    /// A symlink, or on Windows any reparse point (junctions included).
    pub(crate) fn is_link(m: &Metadata) -> bool {
        #[cfg(unix)]
        {
            m.file_type().is_symlink()
        }
        #[cfg(windows)]
        {
            m.file_type().is_symlink() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        }
    }

    fn symlink_refused(path: &Path) -> NestError {
        NestError::Config(format!(
            "{} is a {LINK}; Nestwork refuses to follow one to a secret. \
             Replace it with the real file or directory",
            path.display()
        ))
    }

    /// What [`symlink_refused`] calls the object.
    #[cfg(unix)]
    const LINK: &str = "symlink";
    #[cfg(windows)]
    const LINK: &str = "symlink or junction (reparse point)";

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
            DirKind::Home if cfg!(windows) => {
                "Replace it with a real directory, or set NEST_HOME to the real path"
            }
            DirKind::Home => {
                "Replace it with a real directory (mode 700), or set NEST_HOME to the real path"
            }
            DirKind::Sub => {
                "Remove the link (its target is not touched); Nestwork creates a private \
                 directory there again"
            }
        };
        NestError::Config(format!(
            "{} is a {LINK}; Nestwork refuses a linked directory for its secrets. {fix}",
            dir.display()
        ))
    }

    fn changed(path: &Path) -> NestError {
        NestError::Config(format!(
            "{} changed while it was being opened; try again",
            path.display()
        ))
    }

    /// Open `path` read-only without following a link, and make sure it is
    /// the object `pre` (from [`lstat`]) described.
    ///
    /// Unchecked: it reads no permissions (mode, owner, Windows DACL). Its
    /// callers check those on the handle it returns ([`check_dir`] here;
    /// [`read_private_file`] does the same after [`open_if_unchanged`]).
    /// Visible only inside `identity` (and its tests) for that reason.
    pub(super) fn open_same_object_unchecked(path: &Path, pre: &Pre) -> Result<File> {
        open_if_unchanged(path, pre)?.ok_or_else(|| changed(path))
    }

    /// Windows: "Access is denied" from an open names the path and a fixed
    /// hint. A DACL that lets no one in (empty, or SYSTEM only) is private,
    /// so the permission check passes it, but this account cannot open it.
    /// The kind stays `PermissionDenied`, so [`read_private_file`] still
    /// treats it as a rename in progress ([`busy`]) until its last attempt.
    /// Unix: the error as it is.
    fn open_error(path: &Path, e: std::io::Error) -> NestError {
        if cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied {
            NestError::Io(std::io::Error::new(
                e.kind(),
                format!(
                    "cannot open {p}: {e}. Your account may have no access to it; see its \
                     permissions with: icacls \"{p}\"",
                    p = path.display()
                ),
            ))
        } else {
            NestError::Io(e)
        }
    }

    /// [`open_same_object_unchecked`], but `None` (not an error) when `path`
    /// now names another object than `pre`, or nothing: a writer replaced it
    /// by rename (or removed it) between the [`lstat`] and the open.
    fn open_if_unchanged(path: &Path, pre: &Pre) -> Result<Option<File>> {
        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        opts.custom_flags(o_nofollow());
        #[cfg(windows)]
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS);
        let file = match opts.open(path) {
            Ok(f) => f,
            Err(e) => {
                return match fs::symlink_metadata(path) {
                    Ok(m) if is_link(&m) => Err(symlink_refused(path)),
                    Err(e2) if e2.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    _ => Err(open_error(path, e)),
                };
            }
        };
        // Windows opens a reparse point itself (no error): refuse it here.
        if is_link(&file.metadata()?) {
            return Err(symlink_refused(path));
        }
        if FileId::of_file(&file)? != pre.id {
            return Ok(None);
        }
        Ok(Some(file))
    }

    /// How often [`read_private_file`] looks again when the file was replaced
    /// while it was being opened. Our own writers replace secrets by rename
    /// ([`write_private_file_atomic`]), so a concurrent read sees this; a path
    /// that keeps changing still ends in an error.
    const OPEN_ATTEMPTS: usize = 8;

    /// Windows: a file that a concurrent rename is replacing can answer
    /// "Access is denied" (ERROR_ACCESS_DENIED) to a stat or an open for a
    /// moment; [`read_private_file`] treats that as busy and looks again
    /// after a short pause. Never on Unix, where it is a real permission error.
    fn busy(e: &std::io::Error) -> bool {
        cfg!(windows) && e.kind() == std::io::ErrorKind::PermissionDenied
    }

    /// Pause before attempt `attempt + 1` after a [`busy`] error: 1, 2, 4 ...
    /// 64 ms (at most ~127 ms over all attempts). Callers run off the async
    /// runtime (the module is blocking).
    fn busy_pause(attempt: usize) {
        std::thread::sleep(std::time::Duration::from_millis(1 << (attempt - 1).min(6)));
    }

    /// Create `dir` 0700 if missing (missing parents too, also 0700), then check it.
    pub(crate) fn ensure_private_dir(dir: &Path) -> Result<()> {
        ensure_private_dir_owned(dir, current_owner())
    }

    /// [`ensure_private_dir`] with the owner given (tests simulate another uid).
    pub(crate) fn ensure_private_dir_owned(dir: &Path, owner: Owner) -> Result<()> {
        ensure_dir(dir, owner, DirKind::Home)
    }

    /// [`ensure_private_dir_owned`] for a dir inside the home (`run/`): the
    /// same checks, with a fix hint that fits it.
    pub(crate) fn ensure_private_subdir_owned(dir: &Path, owner: Owner) -> Result<()> {
        ensure_dir(dir, owner, DirKind::Sub)
    }

    fn ensure_dir(dir: &Path, owner: Owner, kind: DirKind) -> Result<()> {
        match fs::symlink_metadata(dir) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Windows: refuse a dir outside the profile before creating
                // anything there.
                #[cfg(windows)]
                {
                    check_inside_profile(dir)?;
                    create_private_dirs(dir)?;
                }
                #[cfg(unix)]
                {
                    let mut builder = fs::DirBuilder::new();
                    builder.recursive(true);
                    builder.mode(0o700);
                    match builder.create(dir) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            Err(e) => return Err(e.into()),
        }
        check_dir(dir, owner, kind).map(|_| ())
    }

    /// `dir` must be a real directory (not a symlink) owned by us with no
    /// group/other bits (Windows: a private DACL, read from the open dir,
    /// inside the profile, no reparse point on the way). Returns its identity
    /// for a later "still the same dir" check.
    pub(crate) fn check_private_dir(dir: &Path) -> Result<FileId> {
        check_private_dir_owned(dir, current_owner())
    }

    /// [`check_private_dir`] with the owner given (tests simulate another uid).
    pub(crate) fn check_private_dir_owned(dir: &Path, owner: Owner) -> Result<FileId> {
        check_dir(dir, owner, DirKind::Home)
    }

    /// [`check_private_dir`] for a dir inside the home (`run/`).
    pub(crate) fn check_private_subdir(dir: &Path) -> Result<FileId> {
        check_dir(dir, current_owner(), DirKind::Sub)
    }

    fn check_dir(dir: &Path, owner: Owner, kind: DirKind) -> Result<FileId> {
        let pre = match lstat(dir) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(NestError::NotFound {
                    path: dir.display().to_string(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        let meta = &pre.meta;
        if is_link(meta) {
            return Err(dir_symlink_refused(dir, kind));
        }
        if !meta.is_dir() {
            return Err(NestError::Config(format!(
                "{} is not a directory",
                dir.display()
            )));
        }
        #[cfg(unix)]
        {
            let uid = owner;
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
        }
        #[cfg(windows)]
        {
            let _: Owner = owner;
            check_inside_profile(dir)?;
        }
        // The dir itself, opened without following links, must be the one checked.
        let opened = open_same_object_unchecked(dir, &pre)?;
        // Windows: its permissions, read from that open handle.
        #[cfg(windows)]
        check_acl(&opened, dir, ObjectKind::Dir)?;
        drop(opened);
        Ok(pre.id)
    }

    /// Windows boundary: `dir` must be the profile or below it, with no
    /// reparse point between the two (module docs).
    #[cfg(windows)]
    fn check_inside_profile(dir: &Path) -> Result<()> {
        let profile = std::env::home_dir().ok_or_else(|| {
            NestError::Config(
                "cannot find your user profile directory (USERPROFILE); Nestwork keeps its \
                 secrets only inside it on Windows"
                    .into(),
            )
        })?;
        check_inside(dir, &profile)
    }

    /// [`check_inside_profile`] with the profile given (tests).
    ///
    /// Walks from `dir` up to the root. Each existing step is compared with
    /// the profile by identity (so 8.3 short names, case and `\\?\` prefixes
    /// do not matter); below the profile, a reparse point is refused. Steps
    /// that do not exist yet (a home about to be created) are skipped. The
    /// profile itself is the anchor and may be anything the OS set up.
    #[cfg(windows)]
    pub(crate) fn check_inside(dir: &Path, profile: &Path) -> Result<()> {
        let anchor = same_file::Handle::from_path(profile).map_err(|e| {
            NestError::Config(format!(
                "cannot open your user profile directory {}: {e}",
                profile.display()
            ))
        })?;
        for step in dir.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            let pre = match lstat(step) {
                Ok(p) => p,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if pre.id.0 == anchor {
                return Ok(());
            }
            if is_link(&pre.meta) {
                return Err(NestError::Config(format!(
                    "{} is a {LINK} on the way to {}; Nestwork refuses a linked path for its \
                     secrets. Set NEST_HOME to the real path",
                    step.display(),
                    dir.display()
                )));
            }
        }
        Err(NestError::Config(format!(
            "{} is not inside your user profile ({}). On Windows Nestwork keeps its secrets \
             only there, where the profile's permissions keep other users out. Set NEST_HOME \
             to a directory inside it, or unset NEST_HOME",
            dir.display(),
            profile.display()
        )))
    }

    fn parent_of(path: &Path) -> Result<&Path> {
        path.parent()
            .ok_or_else(|| NestError::Config(format!("{} has no parent", path.display())))
    }

    /// Read a private file of at most `max_len` bytes. Its dir must pass
    /// [`check_private_dir`]; the file must not be a symlink (checked before
    /// and at open), must be regular, and must have no group/other mode bit
    /// (error has a `chmod` hint; Windows: a private DACL, `icacls` hint).
    /// Missing file or dir → `NestError::NotFound`.
    pub(crate) fn read_private_file(path: &Path, max_len: u64) -> Result<Vec<u8>> {
        let dir = parent_of(path)?;
        let dir_id = check_private_dir(dir)?;
        let mut attempt = 0;
        let file = loop {
            attempt += 1;
            let pre = match lstat(path) {
                Ok(p) if is_link(&p.meta) => return Err(symlink_refused(path)),
                Ok(p) => p,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(NestError::NotFound {
                        path: path.display().to_string(),
                    });
                }
                Err(e) if busy(&e) && attempt < OPEN_ATTEMPTS => {
                    busy_pause(attempt);
                    continue;
                }
                // Windows: a no-access open is refused too when this account
                // has no access at all; name the path (S5).
                Err(e) => return Err(open_error(path, e)),
            };
            // Refuse non-regular files before opening: opening a FIFO would block.
            if !pre.meta.is_file() {
                return Err(NestError::Config(format!(
                    "{} is not a regular file; remove it",
                    path.display()
                )));
            }
            match open_if_unchanged(path, &pre) {
                Ok(Some(file)) => break file,
                // Replaced by rename (or removed) since the lstat: look again.
                Ok(None) if attempt < OPEN_ATTEMPTS => continue,
                Ok(None) => return Err(changed(path)),
                // After the last attempt the real error is returned.
                Err(NestError::Io(e)) if busy(&e) && attempt < OPEN_ATTEMPTS => {
                    busy_pause(attempt);
                    continue;
                }
                Err(e) => return Err(e),
            }
        };
        // Checks on the open handle, so they cover the file we actually read.
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(NestError::Config(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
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
        }
        // Before a single byte is read.
        #[cfg(windows)]
        check_acl(&file, path, ObjectKind::File)?;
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
        match lstat(dir) {
            Ok(p) if !is_link(&p.meta) && p.id == dir_id => Ok(buf),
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
    /// prefix, a regular file (not a symlink) owned by us (Windows: owners
    /// are not read here; the dir's private DACL, checked before every
    /// write, lets no other account create files in it), last changed more than
    /// [`STALE_TEMP_AGE`] ago. A live writer finishes within seconds, so its
    /// temp file is never that old. Best effort: errors are ignored.
    fn sweep_stale_temps(dir: &Path, name: &std::ffi::OsStr) {
        let prefix = temp_prefix(name);
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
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
            #[cfg(unix)]
            let ours = meta.uid() == current_uid();
            #[cfg(windows)]
            let ours = true;
            if meta.file_type().is_file() && !is_link(&meta) && ours && old {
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
        // create_new = O_CREAT|O_EXCL (Windows: CREATE_NEW): never follows or
        // reuses an existing path. Windows: created with the private DACL.
        #[cfg(unix)]
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(o_nofollow())
            .open(&tmp)?;
        #[cfg(windows)]
        let mut f = winacl::create_file(
            &tmp,
            &private_descriptor(ObjectKind::File)?,
            winacl::Create::NewForWrite,
        )?;
        let res = (|| -> std::io::Result<Metadata> {
            // The umask can only remove bits, but make 0600 explicit anyway.
            #[cfg(unix)]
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
    /// report a secret as safely stored when that is unknown. Windows: no
    /// directory fsync exists (module docs); nothing to do.
    fn sync_dir(dir: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            let _ = dir;
            Ok(())
        }
        #[cfg(unix)]
        {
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
    }

    /// Atomically replace `path` with `bytes` (temp file + rename). The parent
    /// must already be a private dir. An existing symlink at `path` is refused
    /// (rename would replace the link, but its presence means tampering).
    /// Returns the metadata of the file now at `path`.
    pub(crate) fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<Metadata> {
        if let Ok(m) = fs::symlink_metadata(path)
            && is_link(&m)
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
    /// a symlink (`O_NOFOLLOW`; Windows: any reparse point), anything but a
    /// regular file (checked before opening, so a FIFO cannot block us), and
    /// a file owned by another uid. Windows: created with the private DACL;
    /// an existing one that is not private is refused like a secret file
    /// (Unix tightens its mode instead; module docs say why Windows does not).
    /// The parent must already be a private dir.
    pub(crate) fn open_lock_file(path: &Path) -> Result<File> {
        match fs::symlink_metadata(path) {
            Ok(m) if is_link(&m) => return Err(symlink_refused(path)),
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
        #[cfg(unix)]
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(o_nofollow())
            .open(path);
        #[cfg(windows)]
        let opened = winacl::create_file(
            path,
            &private_descriptor(ObjectKind::File)?,
            winacl::Create::AlwaysReadWrite,
        );
        let file = opened.map_err(|e| match fs::symlink_metadata(path) {
            Ok(m) if is_link(&m) => symlink_refused(path),
            _ => NestError::Io(e),
        })?;
        let meta = file.metadata()?;
        if is_link(&meta) {
            return Err(symlink_refused(path));
        }
        if !meta.is_file() {
            return Err(NestError::Config(format!(
                "{} is not a regular file; remove it",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            let uid = current_uid();
            if meta.uid() != uid {
                return Err(not_owned(path, meta.uid(), uid));
            }
            if meta.mode() & 0o077 != 0 {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
        }
        #[cfg(windows)]
        check_acl(&file, path, ObjectKind::File)?;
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
    #[cfg(unix)]
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::*;

    fn home() -> (tempfile::TempDir, Paths) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path().join("nest home")).unwrap();
        (tmp, paths)
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    /// A file symlink at `link`. Windows: `false` when the OS refuses for
    /// lack of the privilege (not an administrator, no developer mode); the
    /// caller then skips its link checks. `NW_REQUIRE_SYMLINKS=1` (the CI
    /// windows job, whose runner is an administrator) makes that a failure.
    fn symlink_file(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).unwrap();
            true
        }
        #[cfg(windows)]
        {
            win::allowed(std::os::windows::fs::symlink_file(target, link))
        }
    }

    /// A reader racing our own atomic writer reads the old or the new file,
    /// never "changed while it was being opened" (seen on Linux CI with 100
    /// concurrent handshakes recording pending peers in approvals.toml).
    #[test]
    fn read_while_replaced_by_rename_reads_old_or_new() {
        let (_t, paths) = home();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        let target = paths.home().join("approvals.toml");
        private_fs::write_private_file_atomic(&target, b"a").unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let (target, stop) = (target.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut n = 0u32;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let bytes: &[u8] = if (n + w).is_multiple_of(2) {
                            b"b"
                        } else {
                            b"a"
                        };
                        private_fs::write_private_file_atomic(&target, bytes).unwrap();
                        n += 1;
                    }
                    n
                })
            })
            .collect();
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let target = target.clone();
                std::thread::spawn(move || {
                    for _ in 0..2000 {
                        let got = private_fs::read_private_file(&target, 16).unwrap();
                        assert!(got == b"a" || got == b"b", "{got:?}");
                    }
                })
            })
            .collect();
        let read_ok = readers.into_iter().all(|r| r.join().is_ok());
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let writes: u32 = writers.into_iter().map(|w| w.join().unwrap()).sum();
        assert!(read_ok, "a read failed while the file was being replaced");
        assert!(writes > 0, "the writers never ran");
    }

    #[test]
    fn create_then_load_same_key_with_private_modes() {
        let (_t, paths) = home();
        let a = Identity::load_or_create(&paths).unwrap();
        #[cfg(unix)]
        {
            assert_eq!(mode(paths.home()), 0o700);
            assert_eq!(mode(&paths.identity_key()), 0o600);
        }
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
        #[cfg(unix)]
        std::fs::create_dir(paths.home()).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(paths.home(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Windows: a dir made without Nestwork's descriptor inherits its
        // parent's DACL and is refused (see `win::plain_dir_home_is_refused`).
        #[cfg(windows)]
        private_fs::ensure_private_dir(paths.home()).unwrap();
        assert!(matches!(
            Identity::load(&paths),
            Err(NestError::NotFound { .. })
        ));
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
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
        if !symlink_file(&elsewhere, &paths.identity_key()) {
            return;
        }
        for res in [Identity::load(&paths), Identity::load_or_create(&paths)] {
            let msg = res.unwrap_err().to_string();
            assert!(msg.contains("symlink"), "{msg}");
        }
    }

    #[cfg(unix)]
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
        let (t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        let path = paths.identity_key();
        // The reader's lstat saw the real key file …
        let pre = private_fs::lstat(&path).unwrap();
        // … then the path is swapped for a link to another private file.
        let other = t.path().join("other.key");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        opts.open(&other).unwrap().write_all(&[7u8; 32]).unwrap();
        // Made beside it and renamed over it: Windows keeps a deleted name
        // while `pre` holds its handle, a rename replaces it at once.
        let link = paths.home().join("swap");
        if !symlink_file(&other, &link) {
            return;
        }
        std::fs::rename(&link, &path).unwrap();
        let msg = private_fs::open_same_object_unchecked(&path, &pre)
            .unwrap_err()
            .to_string();
        assert!(msg.contains("symlink"), "{msg}");
    }

    #[test]
    fn file_replaced_before_open_is_refused() {
        let (t, paths) = home();
        Identity::load_or_create(&paths).unwrap();
        let path = paths.identity_key();
        let pre = private_fs::lstat(&path).unwrap();
        let other = t.path().join("other.key");
        std::fs::write(&other, [7u8; 32]).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(&other, &path).unwrap();
        let msg = private_fs::open_same_object_unchecked(&path, &pre)
            .unwrap_err()
            .to_string();
        assert!(msg.contains("changed"), "{msg}");
    }

    #[cfg(unix)]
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
    #[cfg(unix)]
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
    fn lock_file_is_private_and_refuses_symlink_and_dir_paths() {
        let (t, paths) = home();
        private_fs::ensure_private_dir(paths.home()).unwrap();
        let lock = paths.home().join("x.lock");
        let f = private_fs::open_lock_file(&lock).unwrap();
        #[cfg(unix)]
        assert_eq!(mode(&lock), 0o600);
        private_fs::lock_exclusive(&f, "x", std::time::Duration::from_secs(1)).unwrap();
        // A second handle (as another process would) times out.
        let g = private_fs::open_lock_file(&lock).unwrap();
        let err =
            private_fs::lock_exclusive(&g, "x", std::time::Duration::from_millis(50)).unwrap_err();
        assert!(matches!(err, NestError::Timeout { .. }), "{err}");
        drop(f);
        private_fs::lock_exclusive(&g, "x", std::time::Duration::from_secs(1)).unwrap();
        // A directory at the path is refused.
        let dir = paths.home().join("d.lock");
        std::fs::create_dir(&dir).unwrap();
        assert!(private_fs::open_lock_file(&dir).is_err());
        // A symlink at the path is refused, and nothing is made at its target.
        let link = paths.home().join("l.lock");
        if symlink_file(&t.path().join("target"), &link) {
            let msg = private_fs::open_lock_file(&link).unwrap_err().to_string();
            assert!(msg.contains("symlink"), "{msg}");
            assert!(!t.path().join("target").exists());
        }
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
        let linked = symlink_file(&outside, &link);

        let again = Identity::load_or_create(&paths).unwrap();
        assert_eq!(again.public_key(), id.public_key());
        assert!(!stale.exists(), "stale temp copy of the key kept");
        assert!(fresh.exists(), "a live writer's temp file was removed");
        assert!(other.exists() && outside.exists());
        if linked {
            assert!(std::fs::symlink_metadata(&link).is_ok());
        }
        #[cfg(unix)]
        {
            assert_eq!(mode(paths.home()), 0o700);
            assert_eq!(mode(&paths.identity_key()), 0o600);
        }
    }

    /// A refused home (symlink) is not swept: the load fails first.
    #[cfg(unix)]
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
        let linked = symlink_file(&unrelated, &link);

        private_fs::write_private_file_atomic(&target, b"x = 1\n").unwrap();
        assert!(!stale.exists(), "stale temp file kept");
        assert!(fresh.exists(), "a live writer's temp file was removed");
        assert!(other.exists() && unrelated.exists());
        if linked {
            assert!(std::fs::symlink_metadata(&link).is_ok());
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"x = 1\n");
    }

    /// The dir fsync after the rename is reported, not ignored. A dir we can
    /// write but not read makes `open(dir)` fail (root reads it anyway).
    #[cfg(unix)]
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

    /// Windows twins of the symlink checks above (junctions, directory
    /// symlinks) and the profile boundary (plan-xplat §2.3, Q3 = C).
    #[cfg(windows)]
    mod win {
        use std::path::Path;
        use std::process::{Command, Stdio};

        use super::*;

        /// `ERROR_PRIVILEGE_NOT_HELD`: creating a symlink needs an
        /// administrator or developer mode.
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;

        /// See [`super::symlink_file`].
        pub(super) fn allowed(made: std::io::Result<()>) -> bool {
            match made {
                Ok(()) => true,
                Err(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) => {
                    assert!(
                        std::env::var_os("NW_REQUIRE_SYMLINKS").is_none(),
                        "NW_REQUIRE_SYMLINKS is set but this account may not make symlinks: {e}"
                    );
                    eprintln!("skipped the symlink part: {e}");
                    false
                }
                Err(e) => panic!("symlink: {e}"),
            }
        }

        /// A directory junction (`mklink /J`; needs no privilege).
        fn junction(target: &Path, link: &Path) {
            let status = Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .stdout(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J failed: {status}");
        }

        fn real_dir(t: &tempfile::TempDir) -> std::path::PathBuf {
            let real = t.path().join("real");
            std::fs::create_dir(&real).unwrap();
            real
        }

        #[test]
        fn junction_home_is_refused_and_nothing_is_written_through_it() {
            let (t, paths) = home();
            let real = real_dir(&t);
            junction(&real, paths.home());
            for res in [Identity::load(&paths), Identity::load_or_create(&paths)] {
                let msg = res.unwrap_err().to_string();
                assert!(msg.contains("junction"), "{msg}");
                assert!(msg.contains("or set NEST_HOME to the real path"), "{msg}");
            }
            assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
        }

        #[test]
        fn symlinked_home_dir_is_refused() {
            let (t, paths) = home();
            let real = real_dir(&t);
            if !allowed(std::os::windows::fs::symlink_dir(&real, paths.home())) {
                return;
            }
            for res in [Identity::load(&paths), Identity::load_or_create(&paths)] {
                let msg = res.unwrap_err().to_string();
                assert!(msg.contains("symlink"), "{msg}");
            }
            assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
        }

        /// A junction higher up (between the profile and the home) is
        /// refused too: the final no-follow open alone would not see it.
        #[test]
        fn junction_above_the_home_is_refused() {
            let t = tempfile::tempdir().unwrap();
            let real = real_dir(&t);
            let via = t.path().join("via");
            junction(&real, &via);
            let paths = Paths::at(via.join("nest")).unwrap();
            let msg = Identity::load_or_create(&paths).unwrap_err().to_string();
            assert!(msg.contains("junction"), "{msg}");
            assert!(msg.contains(&via.display().to_string()), "{msg}");
            assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
        }

        #[test]
        fn junction_swapped_in_before_open_is_refused() {
            let (t, paths) = home();
            private_fs::ensure_private_dir(paths.home()).unwrap();
            let dir = paths.home().join("sub");
            std::fs::create_dir(&dir).unwrap();
            let pre = private_fs::lstat(&dir).unwrap();
            // Moved aside, not deleted: `pre` holds it open, and a deleted
            // name may linger until that handle closes.
            std::fs::rename(&dir, paths.home().join("aside")).unwrap();
            junction(&real_dir(&t), &dir);
            let msg = private_fs::open_same_object_unchecked(&dir, &pre)
                .unwrap_err()
                .to_string();
            assert!(msg.contains("junction"), "{msg}");
        }

        #[test]
        fn lock_file_junction_is_refused() {
            let (t, paths) = home();
            private_fs::ensure_private_dir(paths.home()).unwrap();
            let link = paths.home().join("j.lock");
            junction(&real_dir(&t), &link);
            let msg = private_fs::open_lock_file(&link).unwrap_err().to_string();
            assert!(msg.contains("junction"), "{msg}");
        }

        /// NEST_HOME outside the profile (option C): refused with the
        /// reason, before anything is created.
        #[test]
        fn home_outside_the_profile_is_refused() {
            let t = tempfile::tempdir().unwrap();
            let profile = t.path().join("profile");
            std::fs::create_dir(&profile).unwrap();
            let elsewhere = t.path().join("elsewhere").join(".nestwork");
            let msg = private_fs::check_inside(&elsewhere, &profile)
                .unwrap_err()
                .to_string();
            assert!(msg.contains("not inside your user profile"), "{msg}");
            assert!(msg.contains("NEST_HOME"), "{msg}");
            assert!(!elsewhere.exists());
            // Inside it (existing or not yet), and the profile itself, pass.
            private_fs::check_inside(&profile.join(".nestwork").join("run"), &profile).unwrap();
            private_fs::check_inside(&profile, &profile).unwrap();
            // Same dir under another spelling (8.3 names, case, `\\?\`) too.
            let verbatim = std::fs::canonicalize(&profile).unwrap();
            private_fs::check_inside(&verbatim.join("x"), &profile).unwrap();
        }

        /// The temp dirs the tests use sit inside the real profile
        /// (`%TEMP%`), so the checks above ran against the real boundary.
        #[test]
        fn temp_homes_are_inside_the_real_profile() {
            let (_t, paths) = home();
            private_fs::ensure_private_dir(paths.home()).unwrap();
            private_fs::check_private_dir(paths.home()).unwrap();
        }

        // ---- X-W6: protected DACLs (identity/acl.rs, identity/winacl.rs) ----

        use std::os::windows::fs::OpenOptionsExt;

        use crate::identity::acl::{self, ObjectKind, SecurityInfo, Sid};
        use crate::identity::winacl;

        /// `%SystemRoot%\System32\icacls.exe` on `path`, as this user (never
        /// elevated). Panics with its output when it fails.
        fn icacls(path: &Path, args: &[&str]) {
            let root = std::env::var_os("SystemRoot").expect("SystemRoot");
            let exe = Path::new(&root).join("System32").join("icacls.exe");
            let out = Command::new(exe).arg(path).args(args).output().unwrap();
            assert!(
                out.status.success(),
                "icacls {args:?} failed: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }

        /// Run the `Fix: icacls …` of a refusal exactly as printed (split
        /// like a shell would: double quotes group, no escapes), so the
        /// hint itself is tested.
        fn run_fix(msg: &str) {
            let fix = msg.split_once("Fix: icacls ").expect(msg).1;
            let mut args = Vec::new();
            let (mut cur, mut quoted) = (String::new(), false);
            for c in fix.chars() {
                match c {
                    '"' => quoted = !quoted,
                    ' ' if !quoted => {
                        if !cur.is_empty() {
                            args.push(std::mem::take(&mut cur));
                        }
                    }
                    c => cur.push(c),
                }
            }
            args.push(cur);
            let (path, rest) = args.split_first().unwrap();
            let rest: Vec<&str> = rest.iter().map(String::as_str).collect();
            icacls(Path::new(path), &rest);
        }

        /// Owner and DACL of `path`, read from a no-follow handle.
        fn security_of(path: &Path) -> SecurityInfo {
            let f = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(
                    private_fs::FILE_FLAG_BACKUP_SEMANTICS
                        | private_fs::FILE_FLAG_OPEN_REPARSE_POINT,
                )
                .open(path)
                .unwrap();
            acl::parse_descriptor(&winacl::descriptor_of(&f).unwrap()).unwrap()
        }

        fn me() -> &'static Sid {
            private_fs::current_sid().unwrap()
        }

        /// What Nestwork gives a dir or file it creates.
        fn expected(kind: ObjectKind) -> SecurityInfo {
            acl::parse_descriptor(acl::private_descriptor(me(), kind).as_bytes()).unwrap()
        }

        /// Everyone (`S-1-1-0`) and Users (`S-1-5-32-545`).
        const EVERYONE: &str = "*S-1-1-0";
        const USERS: &str = "*S-1-5-32-545";

        /// Must work 1: a new home, `run/`, each secret file and the lock
        /// files are owned by us with a protected DACL of exactly us +
        /// SYSTEM, read back from the OS.
        #[test]
        fn new_home_run_and_secret_files_get_the_private_dacl() {
            let (_t, paths) = home();
            Identity::load_or_create(&paths).unwrap();
            private_fs::ensure_private_subdir_owned(&paths.run_dir(), private_fs::current_owner())
                .unwrap();
            let key = russh::keys::PrivateKey::from(
                russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[1; 32]),
            )
            .public_key()
            .clone();
            crate::ssh::hostkeys::KnownPeers::new(&paths)
                .check_or_pin("endpoint1", "peer", &key)
                .unwrap();
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(
                    crate::approvals::ApprovalStore::new(&paths).update(|_, _| Ok(((), true))),
                )
                .unwrap();
            drop(private_fs::open_lock_file(&paths.engine_lock()).unwrap());

            let dir = expected(ObjectKind::Dir);
            let file = expected(ObjectKind::File);
            assert_eq!(dir.owner.as_ref(), Some(me()));
            assert!(
                matches!(&dir.dacl, acl::Dacl::Present { protected: true, aces } if aces.len() == 2)
            );
            assert_eq!(security_of(paths.home()), dir);
            assert_eq!(security_of(&paths.run_dir()), dir);
            for f in [
                paths.identity_key(),
                paths.approvals(),
                paths.known_peers(),
                paths.approvals_lock(),
                paths.engine_lock(),
            ] {
                assert!(f.exists(), "{}", f.display());
                assert_eq!(security_of(&f), file, "{}", f.display());
            }
            // And they load.
            Identity::load(&paths).unwrap();
        }

        /// Missing parents of a new home are created private too (`mkdir -p
        /// -m 700`).
        #[test]
        fn missing_parents_of_the_home_are_private() {
            let t = tempfile::tempdir().unwrap();
            let paths = Paths::at(t.path().join("a").join("b").join("nest")).unwrap();
            Identity::load_or_create(&paths).unwrap();
            for d in [t.path().join("a"), t.path().join("a").join("b")] {
                assert_eq!(
                    security_of(&d),
                    expected(ObjectKind::Dir),
                    "{}",
                    d.display()
                );
            }
        }

        /// Must work 2: a secret file that grants anyone else read is
        /// refused before it is read, with a fix that works.
        #[test]
        fn secret_file_with_an_extra_grant_is_refused() {
            let (_t, paths) = home();
            let id = Identity::load_or_create(&paths).unwrap();
            let before = std::fs::read(paths.identity_key()).unwrap();
            icacls(&paths.identity_key(), &["/grant", &format!("{EVERYONE}:R")]);
            for res in [Identity::load(&paths), Identity::load_or_create(&paths)] {
                let msg = res.unwrap_err().to_string();
                assert!(msg.contains("lets other accounts in (S-1-1-0)"), "{msg}");
                assert!(msg.contains("holds secrets"), "{msg}");
                assert!(msg.contains(r#"/remove:g "*S-1-1-0""#), "{msg}");
                assert!(!msg.contains(" /T"), "{msg}");
            }
            // Refused, not replaced by a new key.
            assert_eq!(std::fs::read(paths.identity_key()).unwrap(), before);
            // The same for the other secret files (shared reader).
            private_fs::write_private_file_atomic(&paths.approvals(), b"x").unwrap();
            icacls(&paths.approvals(), &["/grant", &format!("{USERS}:R")]);
            let msg = private_fs::read_private_file(&paths.approvals(), 16)
                .unwrap_err()
                .to_string();
            assert!(msg.contains("S-1-5-32-545"), "{msg}");
            // The printed fix makes it private again.
            run_fix(&Identity::load(&paths).unwrap_err().to_string());
            assert_eq!(
                Identity::load(&paths).unwrap().public_key(),
                id.public_key()
            );
            assert_eq!(
                security_of(&paths.identity_key()),
                expected(ObjectKind::File)
            );
        }

        /// Must work 3: a secret file whose DACL inherits is refused.
        #[test]
        fn inheriting_secret_file_is_refused() {
            let (_t, paths) = home();
            Identity::load_or_create(&paths).unwrap();
            icacls(&paths.identity_key(), &["/inheritance:e"]);
            let msg = Identity::load(&paths).unwrap_err().to_string();
            assert!(msg.contains("inherits permissions"), "{msg}");
            run_fix(&msg);
            Identity::load(&paths).unwrap();
        }

        /// Must work 4: the home or `run/` with a loosened DACL is refused,
        /// and the dir fix (recursive) repairs it.
        #[test]
        fn loosened_home_or_run_dir_is_refused() {
            let (_t, paths) = home();
            Identity::load_or_create(&paths).unwrap();
            let run = paths.run_dir();
            private_fs::ensure_private_subdir_owned(&run, private_fs::current_owner()).unwrap();

            icacls(paths.home(), &["/grant", &format!("{USERS}:(OI)(CI)R")]);
            for res in [
                Identity::load(&paths).map(drop),
                private_fs::ensure_private_dir(paths.home()),
                private_fs::check_private_dir(paths.home()).map(drop),
            ] {
                let msg = res.unwrap_err().to_string();
                assert!(
                    msg.contains("lets other accounts in (S-1-5-32-545)"),
                    "{msg}"
                );
                assert!(msg.contains("it must be private"), "{msg}");
                assert!(msg.ends_with(" /T"), "{msg}");
            }
            run_fix(&Identity::load(&paths).unwrap_err().to_string());
            Identity::load(&paths).unwrap();

            icacls(&run, &["/grant", &format!("{EVERYONE}:R")]);
            let msg = private_fs::check_private_subdir(&run)
                .unwrap_err()
                .to_string();
            assert!(msg.contains("S-1-1-0"), "{msg}");
            let msg = private_fs::ensure_private_subdir_owned(&run, private_fs::current_owner())
                .unwrap_err()
                .to_string();
            run_fix(&msg);
            private_fs::check_private_subdir(&run).unwrap();
        }

        /// An existing home made before X-W6 (a plain dir that inherits from
        /// the profile, files written without a descriptor) is refused, and
        /// the one printed fix for the home repairs everything in it.
        #[test]
        fn plain_dir_home_is_refused() {
            let (_t, paths) = home();
            std::fs::create_dir(paths.home()).unwrap();
            std::fs::write(paths.identity_key(), [7u8; 32]).unwrap();
            let msg = Identity::load(&paths).unwrap_err().to_string();
            assert!(msg.contains("inherits permissions"), "{msg}");
            // The home is refused first (the profile's inherited ACEs).
            assert!(
                msg.contains(&format!(
                    "{} lets other accounts in",
                    paths.home().display()
                )),
                "{msg}"
            );
            run_fix(&msg);
            Identity::load(&paths).unwrap();
            private_fs::check_private_dir(paths.home()).unwrap();
            // What the one fix leaves (icacls orders entries its own way, so
            // compared as sets): the file in it gets exactly the entries of
            // Nestwork's file descriptor; the home the dir's access in four
            // entries, us and SYSTEM each once plain and once `(OI)(CI)`
            // (the plain grants are what `/T` gives the files).
            let full = |flags: u8| {
                [me().to_string(), Sid::local_system().to_string()]
                    .map(|sid| (flags, sid, acl::FILE_ALL_ACCESS))
            };
            let mut want_home = [full(0), full(3)].concat();
            want_home.sort();
            assert_eq!(allow_set(&security_of(paths.home())), want_home);
            let file = allow_set(&security_of(&paths.identity_key()));
            assert_eq!(file, allow_set(&expected(ObjectKind::File)));
            let mut want_file = full(0).to_vec();
            want_file.sort();
            assert_eq!(file, want_file);
        }

        /// `info`'s allow entries as a sorted `(flags, sid, mask)` set,
        /// after asserting it is owned by us with a protected, allow-only
        /// DACL.
        fn allow_set(info: &SecurityInfo) -> Vec<(u8, String, u32)> {
            assert_eq!(info.owner.as_ref(), Some(me()), "{info:?}");
            let acl::Dacl::Present {
                protected: true,
                aces,
            } = &info.dacl
            else {
                panic!("{info:?}");
            };
            let mut set: Vec<_> = aces
                .iter()
                .map(|a| match &a.kind {
                    acl::AceKind::Allow { sid, mask } => (a.flags, sid.to_string(), *mask),
                    other => panic!("{other:?} in {info:?}"),
                })
                .collect();
            set.sort();
            set
        }

        /// Must work 5 (live half; the pure decision is in acl.rs). Windows
        /// lets no standard user give a file to another account (icacls
        /// /setowner fails with ERROR_INVALID_OWNER), so, as the Unix test
        /// does with uids, the expected owner is changed instead.
        #[test]
        fn file_owned_by_another_sid_is_refused() {
            let (_t, paths) = home();
            Identity::load_or_create(&paths).unwrap();
            let f = std::fs::File::open(paths.identity_key()).unwrap();
            private_fs::check_acl_for(&f, &paths.identity_key(), ObjectKind::File, me()).unwrap();
            let other = Sid::local_system();
            let msg =
                private_fs::check_acl_for(&f, &paths.identity_key(), ObjectKind::File, &other)
                    .unwrap_err()
                    .to_string();
            assert!(msg.contains(&format!("is owned by {}", me())), "{msg}");
            assert!(msg.contains("not by you (S-1-5-18)"), "{msg}");
            // I3: the fix takes it back from an Administrator terminal.
            assert!(msg.contains("terminal opened as Administrator"), "{msg}");
            assert!(msg.contains(r#"/setowner "*S-1-5-18", then"#), "{msg}");
        }

        /// Must work 6 (live): a deny ACE takes access away, so it never
        /// makes a file "less private".
        #[test]
        fn deny_ace_is_not_more_access() {
            let (_t, paths) = home();
            Identity::load_or_create(&paths).unwrap();
            icacls(
                &paths.identity_key(),
                &["/deny", &format!("{EVERYONE}:(WD)")],
            );
            Identity::load(&paths).unwrap();
        }

        /// Must work 8: the permissions checked are those of the object that
        /// was opened. A private file is checked; a loose one renamed over
        /// it after the `lstat` is not opened at all.
        #[test]
        fn loose_file_swapped_in_before_open_is_refused() {
            let (t, paths) = home();
            Identity::load_or_create(&paths).unwrap();
            let path = paths.identity_key();
            let pre = private_fs::lstat(&path).unwrap();
            let loose = t.path().join("loose.key");
            std::fs::write(&loose, [7u8; 32]).unwrap();
            icacls(&loose, &["/grant", &format!("{EVERYONE}:R")]);
            std::fs::rename(&loose, &path).unwrap();
            let msg = private_fs::open_same_object_unchecked(&path, &pre)
                .unwrap_err()
                .to_string();
            assert!(msg.contains("changed"), "{msg}");
            // A fresh read opens the new object and judges its own DACL.
            let msg = Identity::load(&paths).unwrap_err().to_string();
            assert!(msg.contains("S-1-1-0"), "{msg}");
        }

        /// Must work 8 (S1), at the level of the check itself: `check_acl`
        /// judges the object behind the `File` it is given, whatever the path
        /// names by then. There is no seam between the open and the check
        /// in `read_private_file` without a test-only hook in production
        /// code, so this proves the property the code relies on: the check
        /// takes the handle (`GetKernelObjectSecurity` on it), never a path.
        #[test]
        fn acl_check_judges_the_open_handle_not_the_path() {
            let (t, paths) = home();
            Identity::load_or_create(&paths).unwrap();
            let path = paths.identity_key();
            let check = |f: &std::fs::File| {
                private_fs::check_acl_for(f, &path, ObjectKind::File, me())
                    .map_err(|e| e.to_string())
            };
            // A handle to the private file, then a loose file at its path.
            let private = std::fs::File::open(&path).unwrap();
            let aside = t.path().join("aside.key");
            std::fs::rename(&path, &aside).unwrap();
            let loose = t.path().join("loose.key");
            std::fs::write(&loose, [7u8; 32]).unwrap();
            icacls(&loose, &["/grant", &format!("{EVERYONE}:R")]);
            std::fs::rename(&loose, &path).unwrap();
            check(&private).unwrap();
            // And the reverse: a handle to the loose file, the private one
            // back at the path.
            let opened_loose = std::fs::File::open(&path).unwrap();
            std::fs::rename(&path, &loose).unwrap();
            std::fs::rename(&aside, &path).unwrap();
            let msg = check(&opened_loose).unwrap_err();
            // Everyone, plus what the temp dir passed on to it.
            assert!(msg.contains("lets other accounts in (S-1-1-0"), "{msg}");
            // Loosened while open: the check reads the object's DACL now.
            icacls(&path, &["/grant", &format!("{USERS}:R")]);
            let msg = check(&private).unwrap_err();
            assert!(msg.contains("S-1-5-32-545"), "{msg}");
        }

        /// S3: an existing lock file that others can open is refused, with a
        /// fix (Unix tightens its mode instead; module docs).
        #[test]
        fn loose_lock_file_is_refused() {
            let (_t, paths) = home();
            private_fs::ensure_private_dir(paths.home()).unwrap();
            let lock = paths.approvals_lock();
            drop(private_fs::open_lock_file(&lock).unwrap());
            icacls(&lock, &["/grant", &format!("{EVERYONE}:R")]);
            let msg = private_fs::open_lock_file(&lock).unwrap_err().to_string();
            assert!(msg.contains("lets other accounts in (S-1-1-0)"), "{msg}");
            run_fix(&msg);
            drop(private_fs::open_lock_file(&lock).unwrap());
        }

        /// S5: a DACL that lets this account in no further than its
        /// permissions (here SYSTEM only, plus an explicit deny of reading
        /// for us) is private, but this account cannot open the file: the
        /// error names the path and how to look at its permissions, after
        /// the rename retries.
        ///
        /// The deny ACE is what keeps an elevated administrator out (CI's
        /// runner account): group membership never outweighs a deny. Only a
        /// process that may read any file (backup privilege enabled, as
        /// Nestwork's own opens request backup semantics) gets past it; then
        /// there is nothing to refuse and the test says so and stops. On a
        /// standard account, as on a developer's machine, it always runs.
        #[test]
        fn file_this_account_cannot_open_names_the_path() {
            let (_t, paths) = home();
            Identity::load_or_create(&paths).unwrap();
            let key = paths.identity_key();
            let mine = format!("*{}", me());
            icacls(
                &key,
                &[
                    "/inheritance:r",
                    "/grant:r",
                    "*S-1-5-18:F",
                    "/remove:g",
                    &mine,
                    "/deny",
                    &format!("{mine}:(RD)"),
                ],
            );
            let restore = || {
                icacls(&key, &["/remove:d", &mine]);
                icacls(&key, &["/grant:r", &format!("{mine}:F")]);
            };
            // The same open Nestwork makes (read, backup semantics, no
            // reparse) and a plain one, so CI's log shows what got in.
            let ours = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(
                    private_fs::FILE_FLAG_BACKUP_SEMANTICS
                        | private_fs::FILE_FLAG_OPEN_REPARSE_POINT,
                )
                .open(&key);
            let plain = std::fs::File::open(&key);
            if ours.is_ok() || plain.is_ok() {
                let root = std::env::var_os("SystemRoot").expect("SystemRoot");
                let privs = Command::new(Path::new(&root).join(r"System32\whoami.exe"))
                    .arg("/priv")
                    .output()
                    .map(|o| {
                        String::from_utf8_lossy(&o.stdout)
                            .lines()
                            .filter(|l| l.contains("Backup") || l.contains("Restore"))
                            .map(str::trim)
                            .collect::<Vec<_>>()
                            .join(" | ")
                    });
                // Straight to stderr: libtest hides `eprintln!` of a passing
                // test, and CI's log must show why this one did not run.
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "file_this_account_cannot_open_names_the_path skipped: this \
                     account can open any file (elevated, backup privilege); the \
                     test needs a standard account. Account {}; our open: {:?}; \
                     plain open: {:?}; privileges: {privs:?}; the file's DACL: {:?}",
                    me(),
                    ours.map(drop),
                    plain.map(drop),
                    security_of(&key).dacl,
                );
                restore();
                return;
            }
            let msg = Identity::load(&paths).unwrap_err().to_string();
            let shown = key.display().to_string();
            assert!(msg.contains(&format!("cannot open {shown}")), "{msg}");
            assert!(msg.contains(&format!(r#"icacls "{shown}""#)), "{msg}");
            // The owner may still change the DACL: put ours back.
            restore();
            Identity::load(&paths).unwrap();
        }

        /// I2: a home deeper than MAX_PATH (260) is created, its key written
        /// and read back, and everything passes the DACL check.
        #[test]
        fn long_home_path_works() {
            let t = tempfile::tempdir().unwrap();
            let mut home = t.path().to_path_buf();
            for i in 0..5 {
                home.push(format!("{i}{}", "h".repeat(59)));
            }
            assert!(home.as_os_str().len() > 300, "{}", home.display());
            let paths = Paths::at(home).unwrap();
            let id = Identity::load_or_create(&paths).unwrap();
            assert_eq!(
                Identity::load(&paths).unwrap().public_key(),
                id.public_key()
            );
            assert!(paths.identity_key().as_os_str().len() > 300);
            assert_eq!(security_of(paths.home()), expected(ObjectKind::Dir));
            assert_eq!(
                security_of(&paths.identity_key()),
                expected(ObjectKind::File)
            );
            private_fs::write_private_file_atomic(&paths.approvals(), b"x").unwrap();
            assert_eq!(
                private_fs::read_private_file(&paths.approvals(), 4).unwrap(),
                b"x"
            );
        }
    }
}
