//! Windows security descriptors as plain data (slice X-W6, High review).
//!
//! Safe Rust over bytes only, so it builds and is tested on every OS; the
//! calls into Windows live in `identity/winacl.rs`. This module:
//! - parses the owner and DACL of a self-relative security descriptor
//!   ([`parse_descriptor`]);
//! - decides whether it is private, the Windows twin of Unix 0600/0700
//!   ([`judge`]);
//! - builds the descriptor Nestwork gives the dirs and files it creates
//!   ([`private_descriptor`]);
//! - words a refusal with an `icacls` fix ([`refusal_message`]).
//!
//! Private means: owned by the current user; a DACL is present and
//! protected (it does not inherit from the parent folder); and no ACE grants
//! any access to a SID other than the current user and LocalSystem. Deny
//! ACEs and allow ACEs with an empty mask grant nothing, so they never count.
//! An ACE type this module cannot read is not private (it may grant access).
//! Inherit-only ACEs count like any other: on a dir they grant access to
//! what is created in it.
//!
//! Administrators are not let in. On Unix, 0600 keeps every other account
//! out and only root gets in, by privilege, not by the mode. On Windows an
//! administrator gets in the same way (take ownership, backup privilege),
//! so an ACE for them would only add a quieter way in.
//!
//! Formats: [MS-DTYP] 2.4.2.2 (SID), 2.4.4.1 (ACE_HEADER), 2.4.4.2
//! (ACCESS_ALLOWED_ACE), 2.4.5 (ACL), 2.4.6 (SECURITY_DESCRIPTOR,
//! self-relative). Integers are little-endian, except the SID's 48-bit
//! identifier authority (big-endian).

use std::fmt;
use std::path::Path;

/// `FILE_ALL_ACCESS` (winnt.h): what the owner gets, like `rwx` on Unix.
pub(crate) const FILE_ALL_ACCESS: u32 = 0x001F_01FF;

/// `SECURITY_DESCRIPTOR_CONTROL` bits (winnt.h).
const SE_DACL_PRESENT: u16 = 0x0004;
const SE_DACL_PROTECTED: u16 = 0x1000;
const SE_SELF_RELATIVE: u16 = 0x8000;

/// Size of the self-relative header: revision, sbz1, control, 4 offsets.
const SD_HEADER_LEN: usize = 20;
/// Size of an ACL header: revision, sbz1, size, count, sbz2.
const ACL_HEADER_LEN: usize = 8;
/// `ACL_REVISION` and `ACL_REVISION_DS` (the latter allows object ACEs).
const ACL_REVISIONS: [u8; 2] = [2, 4];
/// `ACCESS_ALLOWED_ACE_TYPE`.
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x00;
/// Deny ACE types (plain, object, callback, callback object): they only
/// take access away.
const DENY_ACE_TYPES: [u8; 4] = [0x01, 0x06, 0x0A, 0x0C];
/// `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`: what a dir passes on.
const INHERIT_TO_CHILDREN: u8 = 0x01 | 0x02;
/// `SID_MAX_SUB_AUTHORITIES`.
const MAX_SUB_AUTHORITIES: usize = 15;

/// A security identifier (revision 1).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Sid {
    /// 48-bit identifier authority.
    authority: u64,
    sub_authorities: Vec<u32>,
}

impl Sid {
    /// `S-1-5-18`, LocalSystem: the OS itself (services, backup, indexing).
    pub(crate) fn local_system() -> Self {
        Self {
            authority: 5,
            sub_authorities: vec![18],
        }
    }

    /// The SID at the start of `bytes`, and how many bytes it takes.
    /// `None` when it is cut short or not a revision-1 SID.
    pub(crate) fn parse(bytes: &[u8]) -> Option<(Self, usize)> {
        let (&revision, rest) = bytes.split_first()?;
        let (&count, rest) = rest.split_first()?;
        let count = usize::from(count);
        if revision != 1 || count > MAX_SUB_AUTHORITIES {
            return None;
        }
        let authority = rest
            .get(..6)?
            .iter()
            .fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
        let sub_authorities = rest
            .get(6..6 + 4 * count)?
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let sid = Self {
            authority,
            sub_authorities,
        };
        let len = sid.len();
        Some((sid, len))
    }

    /// Length of the binary form.
    fn len(&self) -> usize {
        8 + 4 * self.sub_authorities.len()
    }

    /// The binary form.
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len());
        out.push(1);
        // At most 15 sub-authorities (checked when parsed or built here).
        out.push(self.sub_authorities.len() as u8);
        out.extend_from_slice(&self.authority.to_be_bytes()[2..]);
        for s in &self.sub_authorities {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }
}

/// `S-1-5-21-…`, the form `icacls` takes after `*` ([MS-DTYP] 2.4.2.1).
impl fmt::Display for Sid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.authority < 1 << 32 {
            write!(f, "S-1-{}", self.authority)?;
        } else {
            write!(f, "S-1-0x{:012X}", self.authority)?;
        }
        for s in &self.sub_authorities {
            write!(f, "-{s}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Sid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sid({self})")
    }
}

/// What one ACE does, as far as privacy is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AceKind {
    /// `ACCESS_ALLOWED_ACE`: `sid` gets `mask`.
    Allow { sid: Sid, mask: u32 },
    /// Any deny ACE: takes access away, never grants it.
    Deny,
    /// A type this module does not read (object, callback, compound, …).
    Unknown(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ace {
    /// `AceFlags` (inheritance bits).
    pub(crate) flags: u8,
    pub(crate) kind: AceKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dacl {
    /// No DACL (or a NULL one): everyone may do anything.
    Null,
    /// A DACL; `protected` = it does not inherit from the parent.
    Present { protected: bool, aces: Vec<Ace> },
}

/// The owner and DACL of an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecurityInfo {
    pub(crate) owner: Option<Sid>,
    pub(crate) dacl: Dacl,
}

/// A descriptor that is cut short or not in the documented format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BadDescriptor(&'static str);

impl fmt::Display for BadDescriptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unreadable security descriptor ({})", self.0)
    }
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// The bytes from `offset` to the end (a u32 offset from a header).
fn from_offset(b: &[u8], offset: u32) -> Option<&[u8]> {
    b.get(usize::try_from(offset).ok()?..)
}

/// Parse a self-relative security descriptor (owner and DACL; the group
/// and SACL are not read). Every offset and length is bounds-checked.
pub(crate) fn parse_descriptor(b: &[u8]) -> Result<SecurityInfo, BadDescriptor> {
    let bad = BadDescriptor;
    if b.len() < SD_HEADER_LEN || b[0] != 1 {
        return Err(bad("header"));
    }
    let control = u16_at(b, 2).ok_or(bad("header"))?;
    if control & SE_SELF_RELATIVE == 0 {
        return Err(bad("not self-relative"));
    }
    let owner_at = u32_at(b, 4).ok_or(bad("header"))?;
    let dacl_at = u32_at(b, 16).ok_or(bad("header"))?;
    let owner = match owner_at {
        0 => None,
        at => {
            let (sid, _) = from_offset(b, at)
                .and_then(Sid::parse)
                .ok_or(bad("owner"))?;
            Some(sid)
        }
    };
    // DACL_PRESENT with offset 0 is a NULL DACL ([MS-DTYP] 2.4.6).
    let dacl = if control & SE_DACL_PRESENT == 0 || dacl_at == 0 {
        Dacl::Null
    } else {
        let aces = from_offset(b, dacl_at)
            .and_then(parse_acl)
            .ok_or(bad("DACL"))?;
        Dacl::Present {
            protected: control & SE_DACL_PROTECTED != 0,
            aces,
        }
    };
    Ok(SecurityInfo { owner, dacl })
}

/// Parse an ACL at the start of `b`. Each ACE must fit inside the ACL's
/// stated size, and that inside `b`.
fn parse_acl(b: &[u8]) -> Option<Vec<Ace>> {
    if !ACL_REVISIONS.contains(b.first()?) {
        return None;
    }
    let size = usize::from(u16_at(b, 2)?);
    let count = usize::from(u16_at(b, 4)?);
    let acl = b.get(..size)?;
    let mut at = ACL_HEADER_LEN;
    let mut aces = Vec::new();
    for _ in 0..count {
        let kind_byte = *acl.get(at)?;
        let flags = *acl.get(at + 1)?;
        let ace_size = usize::from(u16_at(acl, at + 2)?);
        // At least the 4-byte header, so the walk always moves forward.
        if ace_size < 4 {
            return None;
        }
        let body = acl.get(at + 4..at + ace_size)?;
        let kind = match kind_byte {
            ACCESS_ALLOWED_ACE_TYPE => {
                let mask = u32_at(body, 0)?;
                let (sid, _) = Sid::parse(body.get(4..)?)?;
                AceKind::Allow { sid, mask }
            }
            t if DENY_ACE_TYPES.contains(&t) => AceKind::Deny,
            t => AceKind::Unknown(t),
        };
        aces.push(Ace { flags, kind });
        at += ace_size;
    }
    Some(aces)
}

/// The result of [`judge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Private,
    /// Owned by another account (or by no one). Only that account or an
    /// administrator can change this, so there is no fix to suggest.
    NotOwned {
        owner: Option<Sid>,
    },
    /// Ours, but others may get in. The user can fix it ([`refusal_message`]).
    Loose(Loose),
}

/// Why a descriptor of ours is not private (all reasons found).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Loose {
    /// No DACL at all: everyone may do anything.
    pub(crate) null_dacl: bool,
    /// The DACL inherits from the parent folder.
    pub(crate) inherits: bool,
    /// Other SIDs some ACE grants access to (each once, in ACL order).
    pub(crate) others: Vec<Sid>,
    /// ACE types that cannot be read here (each once).
    pub(crate) unknown: Vec<u8>,
}

/// Is `info` private for `me` (module docs)?
pub(crate) fn judge(info: &SecurityInfo, me: &Sid) -> Verdict {
    if info.owner.as_ref() != Some(me) {
        return Verdict::NotOwned {
            owner: info.owner.clone(),
        };
    }
    let mut loose = Loose::default();
    match &info.dacl {
        Dacl::Null => loose.null_dacl = true,
        Dacl::Present { protected, aces } => {
            loose.inherits = !protected;
            let system = Sid::local_system();
            for ace in aces {
                match &ace.kind {
                    AceKind::Allow { mask: 0, .. } | AceKind::Deny => {}
                    AceKind::Allow { sid, .. } => {
                        if *sid != *me && *sid != system && !loose.others.contains(sid) {
                            loose.others.push(sid.clone());
                        }
                    }
                    AceKind::Unknown(t) => {
                        if !loose.unknown.contains(t) {
                            loose.unknown.push(*t);
                        }
                    }
                }
            }
        }
    }
    if loose == Loose::default() {
        Verdict::Private
    } else {
        Verdict::Loose(loose)
    }
}

/// What a descriptor is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObjectKind {
    Dir,
    File,
}

/// A self-relative security descriptor built by [`private_descriptor`]: the
/// only thing `winacl` hands to Windows as security attributes. Windows
/// follows the offsets inside it, so arbitrary bytes there would make it
/// read outside the buffer; the field is private to this module, so no
/// other code can build one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrivateDescriptor(Vec<u8>);

impl PrivateDescriptor {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The descriptor Nestwork creates its dirs and files with: owner `me`; a
/// protected DACL granting full access to `me` and LocalSystem, and nothing
/// else. On a dir both ACEs are also inherited by what is created in it, so
/// a file another program makes there without a descriptor is private too
/// (also after the dir fix of [`refusal_message`], which sets the same ACEs).
pub(crate) fn private_descriptor(me: &Sid, kind: ObjectKind) -> PrivateDescriptor {
    let flags = match kind {
        ObjectKind::Dir => INHERIT_TO_CHILDREN,
        ObjectKind::File => 0,
    };
    let owner = me.to_bytes();
    let aces: Vec<Vec<u8>> = [me.clone(), Sid::local_system()]
        .iter()
        .map(|sid| {
            let sid = sid.to_bytes();
            let mut ace = Vec::with_capacity(8 + sid.len());
            ace.push(ACCESS_ALLOWED_ACE_TYPE);
            ace.push(flags);
            // A SID is at most 68 bytes: every size here fits a u16.
            ace.extend_from_slice(&((8 + sid.len()) as u16).to_le_bytes());
            ace.extend_from_slice(&FILE_ALL_ACCESS.to_le_bytes());
            ace.extend_from_slice(&sid);
            ace
        })
        .collect();
    let acl_len = ACL_HEADER_LEN + aces.iter().map(Vec::len).sum::<usize>();
    let dacl_at = SD_HEADER_LEN + owner.len();

    let mut sd = Vec::with_capacity(dacl_at + acl_len);
    sd.push(1); // revision
    sd.push(0); // sbz1
    sd.extend_from_slice(&(SE_DACL_PRESENT | SE_DACL_PROTECTED | SE_SELF_RELATIVE).to_le_bytes());
    sd.extend_from_slice(&(SD_HEADER_LEN as u32).to_le_bytes()); // owner
    sd.extend_from_slice(&0u32.to_le_bytes()); // group: the creator's default
    sd.extend_from_slice(&0u32.to_le_bytes()); // SACL: none
    sd.extend_from_slice(&(dacl_at as u32).to_le_bytes());
    sd.extend_from_slice(&owner);
    sd.push(ACL_REVISIONS[0]);
    sd.push(0); // sbz1
    sd.extend_from_slice(&(acl_len as u16).to_le_bytes());
    sd.extend_from_slice(&(aces.len() as u16).to_le_bytes());
    sd.extend_from_slice(&0u16.to_le_bytes()); // sbz2
    for ace in aces {
        sd.extend_from_slice(&ace);
    }
    PrivateDescriptor(sd)
}

/// The error text for a refused `path`, or `None` when `verdict` is
/// [`Verdict::Private`]. The fix contains only the path and SIDs (never
/// peer-supplied text).
///
/// - Not ours: taking it back needs a terminal opened as Administrator
///   (`/setowner`, recursive for a dir), or moving it away.
/// - Loose: `/inheritance:r` drops inherited entries, `/grant:r` sets ours,
///   `/remove:g` drops the other SIDs found on `path` itself. For a dir the
///   fix is recursive (`/T`), so it also repairs what is inside: every entry
///   inherited from the profile goes, which is all a home made by a build
///   before X-W6 has. A file inside that was given access directly (to a SID
///   not on the dir) keeps it, and the next run names that file with its
///   own fix. A dir's grants come twice, plain and `(OI)(CI)`: with `/T`,
///   an `(OI)(CI)` grant alone leaves files with an empty DACL, and a plain
///   one alone leaves dirs that pass nothing on. Together they give files
///   exactly what [`private_descriptor`] gives them, and dirs the same
///   access in four entries (each SID plain and `(OI)(CI)`), which is just
///   as private (tested: `plain_dir_home_is_refused`).
pub(crate) fn refusal_message(
    path: &Path,
    kind: ObjectKind,
    me: &Sid,
    verdict: &Verdict,
) -> Option<String> {
    let loose = match verdict {
        Verdict::Private => return None,
        Verdict::NotOwned { owner } => {
            let owner = owner
                .as_ref()
                .map_or_else(|| "no one".to_string(), ToString::to_string);
            let recursive = if kind == ObjectKind::Dir { " /T" } else { "" };
            return Some(format!(
                "{p} is owned by {owner}, not by you ({me}); Nestwork refuses to use it. \
                 To take it back, run from a terminal opened as Administrator: \
                 icacls \"{p}\" /setowner \"*{me}\"{recursive}, then run Nestwork again \
                 (it names anything else to fix). Or move it out of the way and Nestwork \
                 creates a new one, losing what it held (for the home or identity.key: a new \
                 identity that every peer must approve again)",
                p = path.display()
            ));
        }
        Verdict::Loose(l) => l,
    };
    let mut why = Vec::new();
    if loose.null_dacl {
        why.push("has no access list, so every account may open it".to_string());
    }
    if !loose.others.is_empty() {
        let sids: Vec<String> = loose.others.iter().map(ToString::to_string).collect();
        why.push(format!("lets other accounts in ({})", sids.join(", ")));
    }
    if loose.inherits {
        why.push("inherits permissions from its parent folder".to_string());
    }
    if !loose.unknown.is_empty() {
        let types: Vec<String> = loose.unknown.iter().map(|t| format!("{t:#04x}")).collect();
        why.push(format!(
            "has access entries Nestwork cannot read (type {}); remove them in \
             Properties > Security > Advanced first",
            types.join(", ")
        ));
    }
    let what = match kind {
        ObjectKind::Dir => "it must be private",
        ObjectKind::File => "it holds secrets and must be private",
    };
    let system = Sid::local_system();
    let mut fix = format!("icacls \"{}\" /inheritance:r /grant:r", path.display());
    for sid in [me, &system] {
        fix.push_str(&format!(" \"*{sid}:F\""));
        if kind == ObjectKind::Dir {
            fix.push_str(&format!(" \"*{sid}:(OI)(CI)F\""));
        }
    }
    if !loose.others.is_empty() {
        fix.push_str(" /remove:g");
        for sid in &loose.others {
            fix.push_str(&format!(" \"*{sid}\""));
        }
    }
    if kind == ObjectKind::Dir {
        fix.push_str(" /T");
    }
    Some(format!(
        "{} {}; {what}. Fix: {fix}",
        path.display(),
        why.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid(s: &str) -> Sid {
        let mut parts = s.strip_prefix("S-1-").unwrap().split('-');
        let authority = parts.next().unwrap().parse().unwrap();
        Sid {
            authority,
            sub_authorities: parts.map(|p| p.parse().unwrap()).collect(),
        }
    }

    fn me() -> Sid {
        sid("S-1-5-21-1000-2000-3000-1001")
    }

    fn allow(s: &Sid, mask: u32) -> Ace {
        Ace {
            flags: 0,
            kind: AceKind::Allow {
                sid: s.clone(),
                mask,
            },
        }
    }

    fn info(owner: Option<Sid>, protected: bool, aces: Vec<Ace>) -> SecurityInfo {
        SecurityInfo {
            owner,
            dacl: Dacl::Present { protected, aces },
        }
    }

    /// Build a self-relative descriptor from parts (tests of the parser).
    fn descriptor(control: u16, owner: Option<&Sid>, dacl: Option<Vec<u8>>) -> Vec<u8> {
        let mut sd = vec![1, 0];
        sd.extend_from_slice(&control.to_le_bytes());
        sd.extend_from_slice(&[0; 16]);
        if let Some(o) = owner {
            let at = sd.len() as u32;
            sd[4..8].copy_from_slice(&at.to_le_bytes());
            sd.extend_from_slice(&o.to_bytes());
        }
        if let Some(acl) = dacl {
            let at = sd.len() as u32;
            sd[16..20].copy_from_slice(&at.to_le_bytes());
            sd.extend_from_slice(&acl);
        }
        sd
    }

    /// An ACL of raw ACEs (type, flags, body).
    fn acl(aces: &[(u8, u8, Vec<u8>)]) -> Vec<u8> {
        let body: Vec<u8> = aces
            .iter()
            .flat_map(|(t, f, b)| {
                let mut a = vec![*t, *f];
                a.extend_from_slice(&((4 + b.len()) as u16).to_le_bytes());
                a.extend_from_slice(b);
                a
            })
            .collect();
        let mut out = vec![2, 0];
        out.extend_from_slice(&((8 + body.len()) as u16).to_le_bytes());
        out.extend_from_slice(&(aces.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&body);
        out
    }

    fn mask_sid(mask: u32, s: &Sid) -> Vec<u8> {
        let mut b = mask.to_le_bytes().to_vec();
        b.extend_from_slice(&s.to_bytes());
        b
    }

    const SELF_REL_DACL: u16 = SE_SELF_RELATIVE | SE_DACL_PRESENT;

    #[test]
    fn sid_round_trips_and_prints_like_windows() {
        let s = me();
        let bytes = s.to_bytes();
        assert_eq!(bytes.len(), 8 + 4 * 5);
        assert_eq!(Sid::parse(&bytes), Some((s.clone(), bytes.len())));
        assert_eq!(s.to_string(), "S-1-5-21-1000-2000-3000-1001");
        assert_eq!(Sid::local_system().to_string(), "S-1-5-18");
        // Binary form of S-1-5-18 (well known).
        assert_eq!(
            Sid::local_system().to_bytes(),
            [1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]
        );
        // A 48-bit authority prints in hex ([MS-DTYP] 2.4.2.1).
        let big = Sid {
            authority: 1 << 40,
            sub_authorities: vec![7],
        };
        assert_eq!(big.to_string(), "S-1-0x010000000000-7");
        assert_eq!(Sid::parse(&big.to_bytes()).unwrap().0, big);
    }

    #[test]
    fn bad_sids_are_refused() {
        let good = me().to_bytes();
        assert!(Sid::parse(&good[..good.len() - 1]).is_none(), "cut short");
        assert!(Sid::parse(&[]).is_none());
        let mut rev = good.clone();
        rev[0] = 2;
        assert!(Sid::parse(&rev).is_none(), "revision");
        let mut many = good.clone();
        many[1] = 16;
        assert!(Sid::parse(&many).is_none(), "more than 15 sub-authorities");
    }

    /// Must work 1 (format side): what Nestwork creates parses back to
    /// owner = me, protected, exactly me + SYSTEM with full access; a dir's
    /// ACEs are inherited by its children, a file's are not.
    #[test]
    fn private_descriptor_round_trips_and_is_private() {
        for (kind, flags) in [(ObjectKind::Dir, 0x03), (ObjectKind::File, 0)] {
            let sd = private_descriptor(&me(), kind);
            let sd = sd.as_bytes();
            let parsed = parse_descriptor(sd).unwrap();
            let expected = info(
                Some(me()),
                true,
                vec![
                    Ace {
                        flags,
                        ..allow(&me(), FILE_ALL_ACCESS)
                    },
                    Ace {
                        flags,
                        ..allow(&Sid::local_system(), FILE_ALL_ACCESS)
                    },
                ],
            );
            assert_eq!(parsed, expected);
            assert_eq!(judge(&parsed, &me()), Verdict::Private);
            assert_eq!(sd.len() % 4, 0, "ACL and SIDs stay 4-byte aligned");
        }
    }

    /// Must work 2 and 4 (decision): any other SID granted access is refused.
    #[test]
    fn extra_allow_ace_is_loose() {
        let everyone = sid("S-1-1-0");
        let users = sid("S-1-5-32-545");
        let v = judge(
            &info(
                Some(me()),
                true,
                vec![
                    allow(&me(), FILE_ALL_ACCESS),
                    allow(&everyone, 0x0012_0089),
                    allow(&users, 1),
                    allow(&everyone, 1),
                ],
            ),
            &me(),
        );
        assert_eq!(
            v,
            Verdict::Loose(Loose {
                others: vec![everyone, users],
                ..Loose::default()
            })
        );
    }

    /// Administrators are another SID like any other (module docs).
    #[test]
    fn administrators_are_not_let_in() {
        let admins = sid("S-1-5-32-544");
        let v = judge(&info(Some(me()), true, vec![allow(&admins, 1)]), &me());
        assert!(matches!(v, Verdict::Loose(l) if l.others == [admins]));
    }

    /// Must work 3 (decision).
    #[test]
    fn inheriting_dacl_is_loose() {
        let v = judge(
            &info(Some(me()), false, vec![allow(&me(), FILE_ALL_ACCESS)]),
            &me(),
        );
        assert_eq!(
            v,
            Verdict::Loose(Loose {
                inherits: true,
                ..Loose::default()
            })
        );
    }

    /// Must work 5 (decision): another owner, or none, is refused; the fix
    /// takes it back from an Administrator terminal (recursive for a dir) or
    /// moves it away, and names only the path and our SID.
    #[test]
    fn other_owner_is_refused() {
        let other = sid("S-1-5-21-1000-2000-3000-1002");
        let admins = sid("S-1-5-32-544");
        for owner in [Some(other), Some(admins), Some(Sid::local_system()), None] {
            let i = info(owner.clone(), true, vec![allow(&me(), FILE_ALL_ACCESS)]);
            let v = judge(&i, &me());
            assert_eq!(v, Verdict::NotOwned { owner });
        }
        let v = Verdict::NotOwned {
            owner: Some(sid("S-1-5-32-544")),
        };
        let file = Path::new(r"C:\Users\u\.nestwork\identity.key");
        let msg = refusal_message(file, ObjectKind::File, &me(), &v).unwrap();
        assert_eq!(
            msg,
            r#"C:\Users\u\.nestwork\identity.key is owned by S-1-5-32-544, not by you (S-1-5-21-1000-2000-3000-1001); Nestwork refuses to use it. To take it back, run from a terminal opened as Administrator: icacls "C:\Users\u\.nestwork\identity.key" /setowner "*S-1-5-21-1000-2000-3000-1001", then run Nestwork again (it names anything else to fix). Or move it out of the way and Nestwork creates a new one, losing what it held (for the home or identity.key: a new identity that every peer must approve again)"#
        );
        let dir = Path::new(r"C:\Users\u\.nestwork");
        let none = Verdict::NotOwned { owner: None };
        let msg = refusal_message(dir, ObjectKind::Dir, &me(), &none).unwrap();
        assert!(msg.contains("is owned by no one"), "{msg}");
        assert!(
            msg.contains(r#"/setowner "*S-1-5-21-1000-2000-3000-1001" /T, then"#),
            "{msg}"
        );
    }

    /// Must work 6: deny ACEs and empty grants never count as more access.
    #[test]
    fn deny_and_empty_grants_do_not_count() {
        let everyone = sid("S-1-1-0");
        let aces = acl(&[
            (0x00, 0, mask_sid(FILE_ALL_ACCESS, &me())),
            (0x01, 0, mask_sid(FILE_ALL_ACCESS, &everyone)),
            (0x00, 0, mask_sid(0, &everyone)),
            // Object and callback deny ACEs: not parsed, never a grant.
            (0x06, 0, vec![0; 12]),
            (0x0A, 0, vec![0; 12]),
            (0x0C, 0, vec![0; 12]),
        ]);
        let sd = descriptor(SELF_REL_DACL | SE_DACL_PROTECTED, Some(&me()), Some(aces));
        let parsed = parse_descriptor(&sd).unwrap();
        assert_eq!(judge(&parsed, &me()), Verdict::Private);
    }

    /// Edge cases: a NULL DACL lets everyone in; an empty protected DACL
    /// lets no one in (private, though unusable); a SYSTEM-only DACL is
    /// private.
    #[test]
    fn null_empty_and_system_only_dacls() {
        for sd in [
            // DACL_PRESENT with offset 0, and no DACL_PRESENT at all.
            descriptor(SELF_REL_DACL | SE_DACL_PROTECTED, Some(&me()), None),
            descriptor(SE_SELF_RELATIVE, Some(&me()), Some(acl(&[]))),
        ] {
            let parsed = parse_descriptor(&sd).unwrap();
            assert_eq!(parsed.dacl, Dacl::Null);
            let v = judge(&parsed, &me());
            assert_eq!(
                v,
                Verdict::Loose(Loose {
                    null_dacl: true,
                    ..Loose::default()
                })
            );
            let msg = refusal_message(Path::new("C:/h/f"), ObjectKind::File, &me(), &v).unwrap();
            assert!(msg.contains("every account may open it"), "{msg}");
        }
        let empty = descriptor(
            SELF_REL_DACL | SE_DACL_PROTECTED,
            Some(&me()),
            Some(acl(&[])),
        );
        assert_eq!(
            judge(&parse_descriptor(&empty).unwrap(), &me()),
            Verdict::Private
        );
        let system_only = info(
            Some(me()),
            true,
            vec![allow(&Sid::local_system(), FILE_ALL_ACCESS)],
        );
        assert_eq!(judge(&system_only, &me()), Verdict::Private);
    }

    /// ACE types not read here (object, callback, compound allow, or any
    /// future type) may grant access: not private.
    #[test]
    fn unknown_ace_types_are_loose() {
        for t in [0x04u8, 0x05, 0x09, 0x0B, 0x11, 0xFF] {
            let aces = acl(&[
                (0x00, 0, mask_sid(FILE_ALL_ACCESS, &me())),
                (t, 0, vec![0; 12]),
            ]);
            let sd = descriptor(SELF_REL_DACL | SE_DACL_PROTECTED, Some(&me()), Some(aces));
            let v = judge(&parse_descriptor(&sd).unwrap(), &me());
            assert_eq!(
                v,
                Verdict::Loose(Loose {
                    unknown: vec![t],
                    ..Loose::default()
                }),
                "type {t:#x}"
            );
            let msg = refusal_message(Path::new("C:/h/f"), ObjectKind::File, &me(), &v).unwrap();
            assert!(msg.contains("cannot read"), "{msg}");
        }
    }

    /// Inherit-only ACEs for others count: on a dir they grant access to
    /// what is created in it.
    #[test]
    fn inherit_only_grant_counts() {
        let users = sid("S-1-5-32-545");
        let aces = acl(&[(0x00, 0x0B, mask_sid(1, &users))]);
        let sd = descriptor(SELF_REL_DACL | SE_DACL_PROTECTED, Some(&me()), Some(aces));
        let v = judge(&parse_descriptor(&sd).unwrap(), &me());
        assert!(matches!(v, Verdict::Loose(l) if l.others == [users]));
    }

    /// Hostile or broken descriptors are errors, never a panic or a
    /// "private" verdict.
    #[test]
    fn malformed_descriptors_are_errors() {
        let good = private_descriptor(&me(), ObjectKind::File)
            .as_bytes()
            .to_vec();
        // Every truncation is an error.
        for len in 0..good.len() {
            assert!(parse_descriptor(&good[..len]).is_err(), "len {len}");
        }
        let edit = |at: usize, v: u8| {
            let mut b = good.clone();
            b[at] = v;
            b
        };
        // Revision, absolute (not self-relative) form.
        assert!(parse_descriptor(&edit(0, 2)).is_err());
        assert!(parse_descriptor(&edit(3, 0x00)).is_err());
        // Offsets past the end.
        assert!(parse_descriptor(&edit(7, 0xFF)).is_err());
        assert!(parse_descriptor(&edit(19, 0xFF)).is_err());
        let dacl_at = u32_at(&good, 16).unwrap() as usize;
        // ACL revision, ACL size beyond the buffer, an ACE count too high.
        assert!(parse_descriptor(&edit(dacl_at, 3)).is_err());
        assert!(parse_descriptor(&edit(dacl_at + 3, 0xFF)).is_err());
        assert!(parse_descriptor(&edit(dacl_at + 4, 3)).is_err());
        // An ACE size below its header (would not move forward) or past the ACL.
        let ace_size_at = dacl_at + ACL_HEADER_LEN + 2;
        assert!(parse_descriptor(&edit(ace_size_at, 2)).is_err());
        assert!(parse_descriptor(&edit(ace_size_at + 1, 0xFF)).is_err());
        // An allow ACE whose SID does not fit in it.
        assert!(parse_descriptor(&edit(ace_size_at, 12)).is_err());
        // Arbitrary bytes never panic.
        let mut x: u32 = 0x1234_5678;
        for _ in 0..2000 {
            let mut b = good.clone();
            for _ in 0..4 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let at = x as usize % b.len();
                b[at] = (x >> 8) as u8;
            }
            let _ = parse_descriptor(&b);
        }
    }

    /// The fix names only the path and SIDs, removes exactly the extra
    /// SIDs, and is recursive for a dir.
    #[test]
    fn refusal_message_has_the_icacls_fix() {
        let everyone = sid("S-1-1-0");
        let v = Verdict::Loose(Loose {
            inherits: true,
            others: vec![everyone],
            ..Loose::default()
        });
        let file = Path::new(r"C:\Users\u\.nestwork\identity.key");
        let msg = refusal_message(file, ObjectKind::File, &me(), &v).unwrap();
        assert_eq!(
            msg,
            r#"C:\Users\u\.nestwork\identity.key lets other accounts in (S-1-1-0); inherits permissions from its parent folder; it holds secrets and must be private. Fix: icacls "C:\Users\u\.nestwork\identity.key" /inheritance:r /grant:r "*S-1-5-21-1000-2000-3000-1001:F" "*S-1-5-18:F" /remove:g "*S-1-1-0""#
        );
        let dir = Path::new(r"C:\Users\u\.nestwork");
        let only_inherits = Verdict::Loose(Loose {
            inherits: true,
            ..Loose::default()
        });
        let msg = refusal_message(dir, ObjectKind::Dir, &me(), &only_inherits).unwrap();
        assert!(msg.contains("it must be private"), "{msg}");
        assert!(!msg.contains("/remove"), "{msg}");
        // A dir's grants come plain and (OI)(CI) (see refusal_message).
        assert!(
            msg.ends_with(
                r#"Fix: icacls "C:\Users\u\.nestwork" /inheritance:r /grant:r "*S-1-5-21-1000-2000-3000-1001:F" "*S-1-5-21-1000-2000-3000-1001:(OI)(CI)F" "*S-1-5-18:F" "*S-1-5-18:(OI)(CI)F" /T"#
            ),
            "{msg}"
        );
        assert_eq!(
            refusal_message(dir, ObjectKind::Dir, &me(), &Verdict::Private),
            None
        );
    }
}
