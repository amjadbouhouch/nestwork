//! The Windows calls behind private dirs and files (slice X-W6, High review).
//!
//! The second and last `unsafe` exception (AGENTS.md; `scripts/unsafe-guard.sh`).
//! Only calls into Windows live here; every decision (is this private? who
//! owns it?) is safe Rust in `identity/acl.rs`, tested on every OS.
//!
//! Rules this file keeps, so each `unsafe` block is easy to check:
//! - Every buffer is Rust-owned (`Vec`), sized by us, and its length is what
//!   the OS is told. No call here returns memory for us to free (no
//!   `LocalFree`), so no error path can leak or double-free one.
//! - Every handle is owned (`OwnedHandle`, `File`) from the moment it
//!   exists; dropping it closes it on every path.
//! - Pointers into a buffer are turned into offsets and read back with
//!   bounds-checked safe code, never dereferenced.
//! - Security descriptors are read from an open handle, never by path.
//!
//! One call here is not about DACLs: [`free_bytes`] (F-2: the free space a
//! received file must leave in Downloads), kept here so Windows calls stay
//! in one file under the same rules.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, HandleOrInvalid, OwnedHandle};
use std::path::Path;

use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, GetTokenInformation,
    OWNER_SECURITY_INFORMATION, SECURITY_ATTRIBUTES, TOKEN_QUERY, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, OPEN_ALWAYS,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::acl::{PrivateDescriptor, Sid};

/// Largest security descriptor or token buffer accepted (a DACL is at most
/// 64 KiB; owner, group and SACL add less than that).
const MAX_BUFFER: usize = 256 * 1024;

/// A buffer aligned for the structures Windows writes into it (`TOKEN_USER`
/// holds a pointer, a descriptor holds u32 fields), viewed as bytes safely.
struct Aligned(Vec<u64>);

impl Aligned {
    fn new(bytes: usize) -> Self {
        Self(vec![0; bytes.div_ceil(8)])
    }

    /// Length in bytes.
    fn byte_len(&self) -> usize {
        self.0.len() * 8
    }

    /// Length in bytes, as the OS is told (at most [`MAX_BUFFER`]).
    fn len_u32(&self) -> u32 {
        // MAX_BUFFER fits in a u32; callers never ask for more.
        self.byte_len() as u32
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }

    /// Base address, to turn a pointer the OS wrote into an offset.
    fn addr(&self) -> usize {
        self.0.as_ptr() as usize
    }

    fn to_bytes(&self, len: usize) -> Vec<u8> {
        let mut out: Vec<u8> = self.0.iter().flat_map(|w| w.to_ne_bytes()).collect();
        out.truncate(len);
        out
    }
}

/// The "how big must it be?" pattern of [`GetTokenInformation`] and
/// [`GetKernelObjectSecurity`]: call with a buffer, and if it was too
/// small, once more with the size the OS asked for. Returns the buffer and
/// the number of bytes the OS says it filled.
fn query(mut call: impl FnMut(&mut Aligned, &mut u32) -> bool) -> io::Result<(Aligned, usize)> {
    let mut buf = Aligned::new(512);
    for _ in 0..2 {
        let mut needed = 0u32;
        if call(&mut buf, &mut needed) {
            let filled = (needed as usize).min(buf.byte_len());
            // Some calls leave `needed` at 0 on success: the whole buffer.
            let filled = if filled == 0 { buf.byte_len() } else { filled };
            return Ok((buf, filled));
        }
        let err = io::Error::last_os_error();
        let size = needed as usize;
        if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
            || size <= buf.byte_len()
            || size > MAX_BUFFER
        {
            return Err(err);
        }
        buf = Aligned::new(size);
    }
    Err(io::Error::other("the security information kept growing"))
}

/// The SID of the user this process runs as (`TokenUser` of its token).
pub(crate) fn current_user_sid() -> io::Result<Sid> {
    let mut raw: HANDLE = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no
    // closing; `raw` is a valid place for the token handle to be written.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken succeeded, so `raw` is a token handle that we
    // own and nothing else closes; OwnedHandle closes it when dropped.
    let token = unsafe { OwnedHandle::from_raw_handle(raw) };

    let (buf, filled) = query(|buf, needed| {
        let len = buf.len_u32();
        // SAFETY: `token` is open with TOKEN_QUERY; the buffer is writable,
        // 8-byte aligned and `len` bytes long; `needed` is a valid u32.
        unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buf.as_mut_ptr(),
                len,
                needed,
            ) != 0
        }
    })?;
    // TOKEN_USER starts with a pointer to the SID, which the OS places inside
    // the same buffer. Read the pointer as a number and the SID as bytes at
    // that offset: no dereference, every access bounds-checked.
    let bytes = buf.to_bytes(filled);
    let ptr_len = std::mem::size_of::<usize>();
    let ptr = bytes
        .get(..ptr_len)
        .and_then(|b| b.try_into().ok())
        .map(usize::from_ne_bytes)
        .ok_or_else(|| io::Error::other("TokenUser: reply too short"))?;
    ptr.checked_sub(buf.addr())
        .and_then(|at| bytes.get(at..))
        .and_then(Sid::parse)
        .map(|(sid, _)| sid)
        .ok_or_else(|| io::Error::other("TokenUser: SID not inside the reply"))
}

/// The owner and DACL of the object behind `file`, as a self-relative
/// security descriptor (parse it with `acl::parse_descriptor`). Reads the
/// open handle, so it describes exactly what was opened. The handle needs
/// READ_CONTROL (any read or write open has it).
pub(crate) fn descriptor_of(file: &File) -> io::Result<Vec<u8>> {
    let what = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let (buf, filled) = query(|buf, needed| {
        let len = buf.len_u32();
        // SAFETY: `file` is an open handle for as long as this borrow; the
        // buffer is writable, aligned and `len` bytes long; `needed` is a
        // valid u32.
        unsafe {
            GetKernelObjectSecurity(file.as_raw_handle(), what, buf.as_mut_ptr(), len, needed) != 0
        }
    })?;
    Ok(buf.to_bytes(filled))
}

/// The NUL-terminated UTF-16 name that [`CreateFileW`] and
/// [`CreateDirectoryW`] get for `path`: its verbatim form, which works at
/// any length (std uses it for long paths). Safe code.
///
/// `path` must be absolute (they all come from `Paths`); a relative one is
/// refused, not guessed. It is first normalized as Win32 does for a plain
/// path (`std::path::absolute`: `/` to `\`, `.` and `..`, trailing dots and
/// spaces), so it names the object std's own opens of the same path reach.
/// Then `C:\…` becomes `\\?\C:\…` and `\\server\share\…` becomes
/// `\\?\UNC\server\share\…`; a path already in device form (`\\?\`, `\\.\`)
/// is kept as it is. (An NT path, `\??\…`, is relative to std: refused.)
fn verbatim_wide(path: &Path) -> io::Result<Vec<u16>> {
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: {why}", path.display()),
        ))
    };
    if path.as_os_str().encode_wide().any(|c| c == 0) {
        return refuse("path contains a NUL character");
    }
    if !path.is_absolute() {
        return refuse("not an absolute path");
    }
    let full: Vec<u16> = std::path::absolute(path)?
        .as_os_str()
        .encode_wide()
        .collect();
    let utf16 = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    let is_drive = |w: &[u16]| {
        matches!(w, [d, c, s, ..]
            if u8::try_from(*d).is_ok_and(|d| d.is_ascii_alphabetic())
                && *c == u16::from(b':')
                && *s == u16::from(b'\\'))
    };
    let mut out = if [r"\\?\", r"\\.\"]
        .iter()
        .any(|p| full.starts_with(&utf16(p)))
    {
        full
    } else if let Some(rest) = full.strip_prefix(utf16(r"\\").as_slice()) {
        [utf16(r"\\?\UNC\").as_slice(), rest].concat()
    } else if is_drive(&full) {
        [utf16(r"\\?\"), full].concat()
    } else {
        return refuse("not a drive or UNC path");
    };
    out.push(0);
    Ok(out)
}

/// `SECURITY_ATTRIBUTES` pointing at `sd` (a copy, aligned), not inheritable.
/// The returned buffer must outlive every use of the attributes. Only a
/// [`PrivateDescriptor`] is accepted: `acl` built it, so every offset in it
/// points inside it (tested there); no caller can hand Windows other bytes.
fn attributes(sd: &PrivateDescriptor) -> (Aligned, SECURITY_ATTRIBUTES) {
    let sd = sd.as_bytes();
    let mut buf = Aligned::new(sd.len());
    for (word, chunk) in buf.0.iter_mut().zip(sd.chunks(8)) {
        let mut b = [0u8; 8];
        b[..chunk.len()].copy_from_slice(chunk);
        *word = u64::from_ne_bytes(b);
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: buf.as_mut_ptr(),
        bInheritHandle: 0,
    };
    (buf, sa)
}

/// Create the directory `path` (absolute, any length) with the descriptor
/// `sd`, so it never exists with other permissions. Its parent must exist.
/// `AlreadyExists` when something is there.
pub(crate) fn create_dir(path: &Path, sd: &PrivateDescriptor) -> io::Result<()> {
    let name = verbatim_wide(path)?;
    let (_sd_buf, sa) = attributes(sd);
    // SAFETY: `name` is NUL-terminated and alive for the call; `sa` points
    // at `_sd_buf`, a descriptor that stays alive until the end of this
    // function and that Windows only reads.
    let ok = unsafe { CreateDirectoryW(name.as_ptr(), &sa) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// How [`create_file`] opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Create {
    /// Write access; fails with `AlreadyExists` if anything is at the path
    /// (`O_CREAT | O_EXCL`).
    NewForWrite,
    /// Read and write; opens the file if it exists (then `sd` is not
    /// applied: the caller checks what it got), else creates it with `sd`.
    AlwaysReadWrite,
}

/// Open or create the file `path` (absolute, any length) with the
/// descriptor `sd` applied at creation, so it never exists with other
/// permissions. A reparse point is opened itself, never followed (the
/// caller refuses it). Sharing is std's default (read, write, delete), so
/// renames over it work.
pub(crate) fn create_file(path: &Path, sd: &PrivateDescriptor, how: Create) -> io::Result<File> {
    let name = verbatim_wide(path)?;
    let (_sd_buf, sa) = attributes(sd);
    let (access, disposition) = match how {
        Create::NewForWrite => (GENERIC_WRITE, CREATE_NEW),
        Create::AlwaysReadWrite => (GENERIC_READ | GENERIC_WRITE, OPEN_ALWAYS),
    };
    // SAFETY: `name` is NUL-terminated and alive for the call; `sa` points
    // at `_sd_buf`, alive until the end of this function and only read; the
    // template handle is null (none).
    let raw = unsafe {
        CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &sa,
            disposition,
            FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: `raw` is what CreateFileW returned: a handle we own, or
    // INVALID_HANDLE_VALUE, which HandleOrInvalid exists to tell apart.
    let checked = unsafe { HandleOrInvalid::from_raw_handle(raw) };
    let handle = OwnedHandle::try_from(checked).map_err(|_| io::Error::last_os_error())?;
    Ok(File::from(handle))
}

/// Free bytes this user may use on the volume of the directory `dir`
/// (absolute, existing): `GetDiskFreeSpaceExW`'s "available to the caller"
/// count, which honours disk quotas. F-2: the free-space check before a
/// received file is accepted into Downloads.
pub(crate) fn free_bytes(dir: &Path) -> io::Result<u64> {
    if !dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not an absolute path",
        ));
    }
    let mut name: Vec<u16> = dir.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains a NUL character",
        ));
    }
    // A directory name ends with a backslash (required for a UNC root).
    if name.last() != Some(&u16::from(b'\\')) {
        name.push(u16::from(b'\\'));
    }
    name.push(0);
    let mut available: u64 = 0;
    // SAFETY: `name` is a NUL-terminated UTF-16 string we own, alive for
    // the call; `available` is a writable u64 the call fills; the total and
    // free-total out-pointers are optional and passed as null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::acl::{self, ObjectKind, Verdict};

    /// The token's user SID is a user account SID, the same on every call.
    #[test]
    fn current_user_sid_is_stable() {
        let a = current_user_sid().unwrap();
        assert_eq!(a, current_user_sid().unwrap());
        assert!(a.to_string().starts_with("S-1-5-"), "{a}");
        assert_ne!(a, Sid::local_system());
    }

    /// What Windows stores for a file created with our descriptor reads back
    /// as exactly that descriptor's owner and DACL.
    #[test]
    fn created_file_reads_back_private() {
        let t = tempfile::tempdir().unwrap();
        let me = current_user_sid().unwrap();
        let sd = acl::private_descriptor(&me, ObjectKind::File);
        let path = t.path().join("f");
        let f = create_file(&path, &sd, Create::NewForWrite).unwrap();
        let got = acl::parse_descriptor(&descriptor_of(&f).unwrap()).unwrap();
        assert_eq!(got, acl::parse_descriptor(sd.as_bytes()).unwrap());
        assert_eq!(acl::judge(&got, &me), Verdict::Private);
        // CREATE_NEW: a second create fails, whatever is there.
        let err = create_file(&path, &sd, Create::NewForWrite).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        // OPEN_ALWAYS opens the existing file.
        drop(create_file(&path, &sd, Create::AlwaysReadWrite).unwrap());
    }

    #[test]
    fn created_dir_reads_back_private() {
        let t = tempfile::tempdir().unwrap();
        let me = current_user_sid().unwrap();
        let sd = acl::private_descriptor(&me, ObjectKind::Dir);
        let path = t.path().join("d");
        create_dir(&path, &sd).unwrap();
        let err = create_dir(&path, &sd).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        // Backup semantics: needed to open a directory.
        let dir = std::os::windows::fs::OpenOptionsExt::custom_flags(
            std::fs::OpenOptions::new().read(true),
            windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
        )
        .open(&path)
        .unwrap();
        let got = acl::parse_descriptor(&descriptor_of(&dir).unwrap()).unwrap();
        assert_eq!(got, acl::parse_descriptor(sd.as_bytes()).unwrap());
    }

    fn verbatim(p: &str) -> io::Result<String> {
        verbatim_wide(Path::new(p)).map(|w| String::from_utf16(&w[..w.len() - 1]).unwrap())
    }

    /// I2: drive and UNC paths get the verbatim prefix after the same
    /// normalization Win32 applies to a plain path; device paths are kept;
    /// relative paths (std counts an NT `\??\` path as one) and NULs are
    /// refused before any call.
    #[test]
    fn paths_become_verbatim() {
        assert_eq!(verbatim(r"C:\a\b").unwrap(), r"\\?\C:\a\b");
        assert_eq!(verbatim(r"C:/a/./x/../b").unwrap(), r"\\?\C:\a\b");
        // Win32 drops trailing dots and spaces of a plain path; so do we.
        assert_eq!(verbatim(r"C:\a\b. .").unwrap(), r"\\?\C:\a\b");
        assert_eq!(verbatim(r"\\srv\share\a").unwrap(), r"\\?\UNC\srv\share\a");
        assert_eq!(verbatim(r"\\?\C:\a\..\b").unwrap(), r"\\?\C:\a\..\b");
        assert_eq!(verbatim(r"\\.\C:\a").unwrap(), r"\\.\C:\a");
        for bad in ["a", r"a\b", r"\a", "C:a", "C:\\a\0b", r"\??\C:\a"] {
            let err = verbatim(bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        let me = current_user_sid().unwrap();
        let sd = acl::private_descriptor(&me, ObjectKind::File);
        let err = create_file(Path::new("rel"), &sd, Create::NewForWrite).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!Path::new("rel").exists());
    }

    /// I2: a file and a dir deeper than MAX_PATH (260) are created.
    #[test]
    fn long_paths_are_created() {
        let t = tempfile::tempdir().unwrap();
        let me = current_user_sid().unwrap();
        let mut dir = t.path().to_path_buf();
        for i in 0..5 {
            dir.push(format!("{i}{}", "d".repeat(59)));
            create_dir(&dir, &acl::private_descriptor(&me, ObjectKind::Dir)).unwrap();
        }
        let file = dir.join("f".repeat(60));
        assert!(file.as_os_str().len() > 330, "{}", file.display());
        let sd = acl::private_descriptor(&me, ObjectKind::File);
        drop(create_file(&file, &sd, Create::NewForWrite).unwrap());
        assert!(std::fs::metadata(&file).unwrap().is_file());
    }
}
