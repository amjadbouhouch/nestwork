//! Files over SFTP (slice S4) against the testkit SSH server running the
//! system's real `sftp-server` over a temp tree, plus a tiny raw-packet SFTP
//! server for what a real file system cannot produce (non-UTF-8 names on
//! APFS, endless folders, a server that never answers).
//! No Rayfish, no sudo, no network beyond `::1`.

// Unix only until the Windows transports land (plan-xplat X-W1..X-W4):
// fake Rayfish, test SSH server, engines or Unix sockets.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nest_core::NestError;
use nest_core::files::{self, EntryKind, FilesOptions, Sftp};
use nest_core::ssh::{self, ConnectOptions, SshPeer, SshSession};
use nest_testkit::homes::TempHome;
use nest_testkit::ssh_server::{TestSshServer, sftp_server_path};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

const USER: &str = "alice";

/// The system `sftp-server`. Missing is a test failure, not a skip: these
/// tests are the proof that S4 works.
macro_rules! need_sftp_server {
    () => {
        sftp_server_path().expect(
            "OpenSSH sftp-server not found: install it (Debian/Ubuntu: \
             `apt-get install openssh-sftp-server`; macOS ships /usr/libexec/sftp-server)",
        )
    };
}

/// A temp tree (`root/home` is the remote home) served over mesh SSH.
struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home_dir: PathBuf,
    _nest: TempHome,
    _srv: TestSshServer,
    session: SshSession,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_sftp_server(None).await
    }

    async fn with_sftp_server(sftp: Option<PathBuf>) -> Self {
        let tmp = tempfile::Builder::new()
            .prefix("nest files")
            .tempdir()
            .unwrap();
        // realpath: macOS temp dirs live behind the /var → /private/var symlink.
        let root = fs::canonicalize(tmp.path()).unwrap();
        let home_dir = root.join("home");
        fs::create_dir(&home_dir).unwrap();
        let mut b = TestSshServer::builder()
            .allow_user(USER)
            .home_dir(&home_dir);
        if let Some(p) = sftp {
            b = b.sftp_server(p);
        }
        let srv = b.start().await.unwrap();
        let nest = TempHome::new().unwrap();
        let peer = SshPeer::new("ep-files-test", Some(srv.ipv6()), "files").with_port(srv.port());
        let session = ssh::connect_with(
            nest.paths(),
            &peer,
            ConnectOptions {
                user: Some(USER.into()),
                ..ConnectOptions::default()
            },
        )
        .await
        .unwrap();
        Self {
            _tmp: tmp,
            root,
            home_dir,
            _nest: nest,
            _srv: srv,
            session,
        }
    }

    fn home(&self) -> &Path {
        &self.home_dir
    }

    fn abs(&self, rel: &str) -> String {
        self.home_dir.join(rel).to_str().unwrap().to_owned()
    }

    async fn sftp(&self) -> Sftp {
        Sftp::start(&self.session).await.unwrap()
    }
}

fn names(l: &files::Listing) -> Vec<&str> {
    l.entries.iter().map(|e| e.name.as_str()).collect()
}

#[tokio::test]
async fn empty_dir_lists_nothing() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    fs::create_dir(fx.home().join("empty")).unwrap();
    let l = files::list(&fx.session, "empty").await.unwrap();
    assert!(l.entries.is_empty(), "{l:?}");
    assert!(!l.truncated);
    assert_eq!(l.path, fx.abs("empty"));
}

#[tokio::test]
async fn home_tilde_and_relative_paths_resolve_to_remote_home() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    fs::create_dir(fx.home().join("Projects")).unwrap();
    fs::write(fx.home().join("Projects/a.txt"), "a").unwrap();
    let sftp = fx.sftp().await;
    assert_eq!(sftp.home().await.unwrap(), fx.home().to_str().unwrap());
    for p in ["", "~", "~/"] {
        let l = sftp.list(p, 10).await.unwrap();
        assert_eq!(names(&l), ["Projects"], "{p:?}");
    }
    for p in ["~/Projects", "Projects", &fx.abs("Projects")] {
        let l = sftp.list(p, 10).await.unwrap();
        assert_eq!(names(&l), ["a.txt"], "{p:?}");
    }
}

#[tokio::test]
async fn missing_path_is_not_found() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    let sftp = fx.sftp().await;
    assert!(matches!(
        sftp.list("nope", 10).await,
        Err(NestError::NotFound { path }) if path == fx.abs("nope")
    ));
    assert!(matches!(
        sftp.read("nope.txt", 10).await,
        Err(NestError::NotFound { .. })
    ));
}

#[tokio::test]
async fn chmod_000_dir_is_permission_denied() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    let locked = fx.home().join("locked");
    fs::create_dir(&locked).unwrap();
    fs::write(locked.join("secret.txt"), "s").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let as_root = fs::read_dir(&locked).is_ok();
    let sftp = fx.sftp().await;
    let list = sftp.list("locked", 10).await;
    let read = sftp.read("locked/secret.txt", 10).await;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    if as_root {
        eprintln!("skip: running as root, chmod 000 does not deny");
        return;
    }
    assert!(
        matches!(list, Err(NestError::PermissionDenied { .. })),
        "{list:?}"
    );
    assert!(
        matches!(read, Err(NestError::PermissionDenied { .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn read_exactly_max_vs_max_plus_one() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    // Spans several 32 KiB requests.
    let max: u64 = 100_000;
    let data: Vec<u8> = (0..=max).map(|i| b'a' + (i % 26) as u8).collect();
    fs::write(fx.home().join("exact"), &data[..max as usize]).unwrap();
    fs::write(fx.home().join("plus1"), &data).unwrap();
    let sftp = fx.sftp().await;

    let exact = sftp.read("exact", max).await.unwrap();
    assert_eq!(exact.bytes, &data[..max as usize]);
    assert!(!exact.truncated);
    assert!(!exact.is_binary);
    assert_eq!(exact.size, Some(max));

    let plus = sftp.read("plus1", max).await.unwrap();
    assert_eq!(plus.bytes, &data[..max as usize]);
    assert!(plus.truncated);

    let small = sftp.read("plus1", 5).await.unwrap();
    assert_eq!(small.bytes, b"abcde");
    assert!(small.truncated);
}

#[tokio::test]
async fn zero_byte_file_reads_empty() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    fs::write(fx.home().join("zero"), b"").unwrap();
    let c = files::read(&fx.session, "zero", files::DEFAULT_MAX_BYTES)
        .await
        .unwrap();
    assert!(c.bytes.is_empty());
    assert!(!c.truncated);
    assert!(!c.is_binary);
    // max 0 on an empty file is not truncated; on a 1-byte file it is.
    fs::write(fx.home().join("one"), b"x").unwrap();
    let sftp = fx.sftp().await;
    assert!(!sftp.read("zero", 0).await.unwrap().truncated);
    let one = sftp.read("one", 0).await.unwrap();
    assert!(one.bytes.is_empty() && one.truncated);
}

#[tokio::test]
async fn binary_file_is_flagged_by_nul_in_first_8k() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    fs::write(fx.home().join("bin"), b"\x7fELF\x02\x01\x01\0\0\0").unwrap();
    let mut late = vec![b'x'; files::BINARY_SNIFF_LEN];
    late.push(0);
    fs::write(fx.home().join("late-nul"), &late).unwrap();
    let sftp = fx.sftp().await;
    assert!(sftp.read("bin", 1024).await.unwrap().is_binary);
    // A NUL after the first 8 KiB does not count.
    assert!(!sftp.read("late-nul", 1 << 20).await.unwrap().is_binary);
}

#[tokio::test]
async fn ten_thousand_entries_capped_at_5000() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    let big = fx.home().join("big");
    fs::create_dir(&big).unwrap();
    for i in 0..10_000 {
        fs::write(big.join(format!("f{i:05}")), b"").unwrap();
    }
    fs::create_dir(big.join("zdir")).unwrap();
    let l = files::list(&fx.session, "big").await.unwrap();
    assert_eq!(l.entries.len(), files::DEFAULT_MAX_ENTRIES);
    assert!(l.truncated);
    // A small folder under the cap is not truncated.
    let sftp = fx.sftp().await;
    let all = sftp.list("big", 20_000).await.unwrap();
    assert_eq!(all.entries.len(), 10_001);
    assert!(!all.truncated);
    assert_eq!(all.entries[0].name, "zdir", "dirs first");
    assert_eq!(all.entries[1].name, "f00000");
}

#[tokio::test]
async fn symlink_loop_listed_as_symlink_not_followed() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    let d = fx.home().join("links");
    fs::create_dir(&d).unwrap();
    symlink("loop-b", d.join("loop-a")).unwrap();
    symlink("loop-a", d.join("loop-b")).unwrap();
    symlink("self", d.join("self")).unwrap();
    symlink("/", d.join("to-root")).unwrap();
    let sftp = fx.sftp().await;
    let l = sftp.list("links", 10).await.unwrap();
    assert_eq!(names(&l), ["loop-a", "loop-b", "self", "to-root"]);
    assert!(
        l.entries.iter().all(|e| e.kind == EntryKind::Symlink),
        "{l:?}"
    );
    // Reading through a loop fails cleanly (ELOOP), it does not hang.
    assert!(sftp.read("links/self", 10).await.is_err());
}

#[tokio::test]
async fn names_with_spaces_newlines_escapes_and_unicode() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    let d = fx.home().join("odd");
    fs::create_dir(&d).unwrap();
    let odd = [
        "with space",
        "new\nline",
        "\x1b[31mred",
        "\u{202E}gnp.exe",
        "日本語.txt",
        "tab\there",
        " lead",
        "back\\slash",
    ];
    for n in odd {
        fs::write(d.join(n), n.as_bytes()).unwrap();
    }
    let sftp = fx.sftp().await;
    let l = sftp.list("odd", 100).await.unwrap();
    let mut want: Vec<&str> = odd.to_vec();
    want.sort();
    assert_eq!(names(&l), want);
    assert!(
        l.entries
            .iter()
            .all(|e| !e.name_lossy && e.kind == EntryKind::File)
    );
    for n in odd {
        let c = sftp.read(&format!("odd/{n}"), 100).await.unwrap();
        assert_eq!(c.bytes, n.as_bytes(), "{n:?}");
        assert_eq!(c.size, Some(n.len() as u64));
    }
    // Escaped for text output: one line each, nothing raw.
    for e in &l.entries {
        let shown = files::escape_text(&e.name);
        assert!(!shown.chars().any(files::is_unsafe_char), "{shown:?}");
    }
}

#[tokio::test]
async fn non_utf8_name_on_real_fs_is_lossy_and_marked() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    need_sftp_server!();
    let fx = Fixture::new().await;
    let d = fx.home().join("raw");
    fs::create_dir(&d).unwrap();
    if fs::write(d.join(OsStr::from_bytes(b"bad\xff\xfename")), b"x").is_err() {
        // APFS (macOS) refuses names that are not UTF-8; the raw-packet test
        // `non_utf8_name_is_lossy_and_marked` covers the client side there.
        eprintln!("skip: this file system rejects non-UTF-8 names");
        return;
    }
    let l = files::list(&fx.session, "raw").await.unwrap();
    assert_eq!(l.entries.len(), 1);
    assert_eq!(l.entries[0].name, "bad\u{FFFD}\u{FFFD}name");
    assert!(l.entries[0].name_lossy);
}

#[tokio::test]
async fn dotdot_path_is_allowed() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    fs::write(fx.root.join("outside.txt"), b"outside home").unwrap();
    fs::create_dir(fx.home().join("sub")).unwrap();
    let sftp = fx.sftp().await;
    let c = sftp.read("../outside.txt", 100).await.unwrap();
    assert_eq!(c.bytes, b"outside home");
    let l = sftp.list("sub/../..", 100).await.unwrap();
    assert!(names(&l).contains(&"outside.txt"), "{l:?}");
    assert!(names(&l).contains(&"home"));
}

#[tokio::test]
async fn file_path_lists_as_one_entry_and_dir_read_is_an_error() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    fs::write(fx.home().join("notes.md"), b"hello").unwrap();
    fs::create_dir(fx.home().join("d")).unwrap();
    let sftp = fx.sftp().await;
    let l = sftp.list("notes.md", 10).await.unwrap();
    assert_eq!(names(&l), ["notes.md"]);
    assert_eq!(l.entries[0].kind, EntryKind::File);
    assert_eq!(l.entries[0].size, Some(5));
    assert_eq!(l.entries[0].mode.map(|m| m & 0o600), Some(0o600));
    assert!(l.entries[0].mtime.is_some());
    match sftp.read("d", 10).await {
        Err(NestError::Io(e)) => assert_eq!(e.kind(), std::io::ErrorKind::IsADirectory),
        other => panic!("{other:?}"),
    }
}

/// `sftp-server` whose output is cut after `bytes`: the channel closes in the
/// middle of a read, as when the peer drops.
fn cut_sftp_server(dir: &Path, real: &Path, bytes: usize) -> PathBuf {
    let script = dir.join("cut-sftp-server.sh");
    let fifo = dir.join("out.fifo");
    // sftp-server writes into a FIFO; `dd bs=1` passes on exactly `bytes`
    // bytes unbuffered (`head -c` would buffer), then the script kills
    // sftp-server and exits, which closes the channel mid-reply.
    // stdin is saved on fd 3 first: POSIX sh without job control gives a
    // background job /dev/null as stdin before its own redirections run, so
    // `0<&0` on the job would read /dev/null (dash does this; macOS sh does not).
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nrm -f '{fifo}'; mkfifo '{fifo}' || exit 1\n\
             exec 3<&0\n\
             '{real}' <&3 >'{fifo}' 3<&- &\npid=$!\n\
             exec 3<&-\n\
             dd bs=1 count={bytes} <'{fifo}' 2>/dev/null\n\
             kill $pid\n",
            fifo = fifo.display(),
            real = real.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[tokio::test]
async fn session_dropped_mid_read_is_an_error_not_partial_content() {
    let real = need_sftp_server!();
    let bin = tempfile::tempdir().unwrap();
    let fx = Fixture::with_sftp_server(Some(cut_sftp_server(bin.path(), &real, 100_000))).await;
    fs::write(fx.home().join("big"), vec![b'z'; 1 << 20]).unwrap();
    let sftp = fx.sftp().await;
    let t = Instant::now();
    let r = sftp.read("big", 1 << 20).await;
    assert!(
        matches!(&r, Err(NestError::PeerOffline { peer }) if peer.contains("SFTP session closed")),
        "{r:?}"
    );
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    // The client stays usable as an error source: later calls fail too.
    assert!(sftp.read("big", 10).await.is_err());
}

#[tokio::test]
async fn ssh_connection_dropped_before_read_is_an_error() {
    need_sftp_server!();
    let fx = Fixture::new().await;
    fs::write(fx.home().join("f"), b"data").unwrap();
    let sftp = fx.sftp().await;
    fx._srv.drop_connections();
    let r = tokio::time::timeout(Duration::from_secs(20), sftp.read("f", 10))
        .await
        .expect("read must end by itself");
    assert!(r.is_err(), "{r:?}");
}

// ---- raw-packet SFTP server (what a real file system cannot produce) ----

#[derive(Clone)]
enum Fake {
    /// One `readdir` batch with these raw names, then EOF.
    Names(Vec<Vec<u8>>),
    /// 100 entries per `readdir`, forever.
    Endless,
    /// Answers `init`, then nothing.
    Silent,
}

fn put_u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_be_bytes());
}

fn put_str(b: &mut Vec<u8>, s: &[u8]) {
    put_u32(b, s.len() as u32);
    b.extend_from_slice(s);
}

fn name_packet(id: u32, names: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![104];
    put_u32(&mut b, id);
    put_u32(&mut b, names.len() as u32);
    for n in names {
        put_str(&mut b, n);
        put_str(&mut b, b"");
        put_u32(&mut b, 0x4); // attrs: permissions only
        put_u32(&mut b, 0o100_644);
    }
    b
}

fn status_packet(id: u32, code: u32) -> Vec<u8> {
    let mut b = vec![101];
    put_u32(&mut b, id);
    put_u32(&mut b, code);
    put_str(&mut b, b"");
    put_str(&mut b, b"");
    b
}

/// Serve `mode` on `io`; returns how many `readdir` requests it answered.
async fn serve_fake(mut io: DuplexStream, mode: Fake) -> usize {
    let mut readdirs = 0;
    let mut sent_names = false;
    loop {
        let Ok(len) = io.read_u32().await else {
            return readdirs;
        };
        let mut body = vec![0; len as usize];
        if io.read_exact(&mut body).await.is_err() {
            return readdirs;
        }
        let kind = body[0];
        let id = u32::from_be_bytes(body[1..5].try_into().unwrap());
        let reply = match (kind, &mode) {
            (1, _) => {
                let mut b = vec![2];
                put_u32(&mut b, 3);
                b
            }
            (_, Fake::Silent) => continue,
            (16, _) => name_packet(id, &[b"/home/fake".to_vec()]),
            (11, _) => {
                let mut b = vec![102];
                put_u32(&mut b, id);
                put_str(&mut b, b"h1");
                b
            }
            (12, Fake::Names(names)) if !sent_names => {
                sent_names = true;
                readdirs += 1;
                name_packet(id, names)
            }
            (12, Fake::Names(_)) => status_packet(id, 1),
            (12, Fake::Endless) => {
                readdirs += 1;
                let batch: Vec<Vec<u8>> = (0..100)
                    .map(|i| format!("e{readdirs}-{i}").into_bytes())
                    .collect();
                name_packet(id, &batch)
            }
            (4, _) => status_packet(id, 0),
            _ => status_packet(id, 2),
        };
        let mut frame = Vec::new();
        put_u32(&mut frame, reply.len() as u32);
        frame.extend_from_slice(&reply);
        if io.write_all(&frame).await.is_err() {
            return readdirs;
        }
    }
}

async fn fake_client(mode: Fake, opts: FilesOptions) -> (Sftp, tokio::task::JoinHandle<usize>) {
    let (client, server) = tokio::io::duplex(1 << 20);
    let task = tokio::spawn(serve_fake(server, mode));
    let sftp = Sftp::over_stream(client, "fake", opts).await.unwrap();
    (sftp, task)
}

#[tokio::test]
async fn non_utf8_name_is_lossy_and_marked() {
    let names = vec![
        b"ok.txt".to_vec(),
        b"bad\xff\xfename".to_vec(),
        b".".to_vec(),
        b"..".to_vec(),
        vec![b'L'; 5000],
    ];
    let (sftp, _task) = fake_client(Fake::Names(names), FilesOptions::default()).await;
    let l = sftp.list("~", 100).await.unwrap();
    assert_eq!(l.path, "/home/fake");
    assert_eq!(l.entries.len(), 3, "`.` and `..` are left out: {l:?}");
    let bad = l
        .entries
        .iter()
        .find(|e| e.name.starts_with("bad"))
        .unwrap();
    assert_eq!(bad.name, "bad\u{FFFD}\u{FFFD}name");
    assert!(bad.name_lossy);
    let long = l.entries.iter().find(|e| e.name.starts_with('L')).unwrap();
    assert_eq!(long.name.len(), files::MAX_NAME_BYTES);
    assert!(long.name_lossy);
    let ok = l.entries.iter().find(|e| e.name == "ok.txt").unwrap();
    assert!(!ok.name_lossy);
    assert_eq!(ok.kind, EntryKind::File);
}

#[tokio::test]
async fn endless_folder_stops_at_cap_memory_bounded() {
    let (sftp, task) = fake_client(Fake::Endless, FilesOptions::default()).await;
    let l = sftp.list("/x", 5_000).await.unwrap();
    assert_eq!(l.entries.len(), 5_000);
    assert!(l.truncated);
    drop(sftp);
    // Reading stopped right at the cap: 50 batches of 100, plus at most one.
    let readdirs = task.await.unwrap();
    assert!((50..=51).contains(&readdirs), "{readdirs}");
}

#[tokio::test]
async fn silent_server_times_out() {
    let opts = FilesOptions {
        request_timeout: Duration::from_secs(1),
        deadline: Duration::from_secs(30),
    };
    let (sftp, _task) = fake_client(Fake::Silent, opts).await;
    let t = Instant::now();
    let r = sftp.list("/x", 10).await;
    assert!(matches!(r, Err(NestError::Timeout { .. })), "{r:?}");
    let took = t.elapsed();
    assert!(
        took >= Duration::from_millis(900) && took < Duration::from_secs(10),
        "{took:?}"
    );
    // The outer deadline holds even if per-request timeouts are long.
    let opts = FilesOptions {
        request_timeout: Duration::from_secs(600),
        deadline: Duration::from_millis(300),
    };
    let (sftp, _task) = fake_client(Fake::Silent, opts).await;
    let t = Instant::now();
    let r = sftp.read("/x", 10).await;
    assert!(matches!(r, Err(NestError::Timeout { .. })), "{r:?}");
    assert!(t.elapsed() < Duration::from_secs(10));
}
