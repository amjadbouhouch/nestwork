//! Runs the fixed root script from `nest_ui::install` through
//! `/usr/bin/osascript ... with administrator privileges` (S-M3, High review):
//! argv only, never a shell string; deadline and output cap.
//!
//! - The argv is `nest_ui::install::osascript_args`: the constant AppleScript,
//!   the uid and the mode word. The uid is checked (positive, equal to our
//!   `getuid()`) before anything starts.
//! - osascript starts with an empty environment (plus a fixed PATH), stdin
//!   from /dev/null.
//! - One prompt at a time per process: a second call while one runs gets
//!   `InProgress` and starts nothing.
//! - The run is killed at the mode's deadline (`Timeout`); stdout and stderr
//!   are each kept up to `OUTPUT_CAP` bytes, the rest read and dropped so the
//!   child never blocks on a full pipe.
//!
//! Blocking: call [`run`] from a blocking thread (`spawn_blocking`), never a
//! runtime thread. S-M6 (Setup window) is the caller.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nest_ui::install::{self, InstallError, Mode, OUTPUT_CAP, Uid};

const OSASCRIPT: &str = "/usr/bin/osascript";

/// Set while a privileged run is in progress in this process.
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// After the child exits, how long to wait for its pipes to close (a
/// grandchild may hold them open).
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Run `mode` as root for `uid` (must be this process's uid). `Ok` carries
/// the tail of the script's messages. See the module doc.
#[allow(dead_code)] // S-M6 (Setup window) calls it.
pub fn run(mode: Mode, uid: u32) -> Result<String, InstallError> {
    let own = rustix::process::getuid().as_raw();
    run_with(
        Path::new(OSASCRIPT),
        &IN_FLIGHT,
        mode,
        uid,
        own,
        mode.deadline(),
    )
}

/// Holds the in-flight flag; clears it on drop (also on panic).
struct InFlight<'a>(&'a AtomicBool);

impl<'a> InFlight<'a> {
    fn take(flag: &'a AtomicBool) -> Result<Self, InstallError> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| InFlight(flag))
            .map_err(|_| InstallError::InProgress)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// [`run`] with the osascript path, the in-flight flag, our uid and the
/// deadline given (tests pass a fake osascript and their own flag).
fn run_with(
    osascript: &Path,
    flag: &AtomicBool,
    mode: Mode,
    uid: u32,
    own_uid: u32,
    deadline: Duration,
) -> Result<String, InstallError> {
    let uid = Uid::checked(uid, own_uid)?;
    let _flight = InFlight::take(flag)?;
    let mut child = Command::new(osascript)
        .args(install::osascript_args(uid, mode))
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| InstallError::Spawn(format!("cannot start osascript ({})", e.kind())))?;

    let (tx, rx) = mpsc::channel();
    let readers = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ];
    for (i, pipe) in readers.into_iter().enumerate() {
        if let Some(pipe) = pipe {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send((i, read_capped(pipe, OUTPUT_CAP)));
            });
        }
    }
    drop(tx);

    wait_until(&mut child, deadline)?;

    let mut out: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
    let end = Instant::now() + DRAIN_GRACE;
    for _ in 0..2 {
        match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok((i, buf)) => out[i] = buf,
            Err(_) => break,
        }
    }
    install::outcome(&out[0], &out[1])
}

/// Wait for `child` to exit; past `deadline`, kill and reap it.
fn wait_until(child: &mut Child, deadline: Duration) -> Result<(), InstallError> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Ok(None) if start.elapsed() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(InstallError::Timeout { after: deadline });
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(InstallError::Spawn(format!(
                    "cannot watch osascript ({})",
                    e.kind()
                )));
            }
        }
    }
}

/// Read `r` to EOF, keeping the first `cap` bytes.
fn read_capped(mut r: impl Read, cap: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::*;

    fn me() -> u32 {
        rustix::process::getuid().as_raw()
    }

    /// A fake osascript: a shell script in a temp dir.
    struct Fake {
        dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl Fake {
        fn new(body: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::Builder::new().prefix("nw-osa").tempdir().unwrap();
            let path = dir.path().join("osascript");
            let script = format!("#!/bin/sh\nD='{}'\n{body}\n", dir.path().display());
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            Fake { dir, path }
        }

        fn file(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn run(
            &self,
            flag: &AtomicBool,
            mode: Mode,
            deadline: Duration,
        ) -> Result<String, InstallError> {
            run_with(&self.path, flag, mode, me(), me(), deadline)
        }
    }

    const SECS_5: Duration = Duration::from_secs(5);

    #[test]
    fn argv_is_exactly_program_uid_and_mode_and_env_is_clean() {
        if me() == 0 {
            return; // root can never be given access; covered by the refusal test
        }
        let fake = Fake::new(
            r#"for a in "$@"; do printf '%s\0' "$a"; done > "$D/argv"
env > "$D/env"
echo 'nestwork-status 0'
echo 'nestwork-setup: done'"#,
        );
        let flag = AtomicBool::new(false);
        for mode in Mode::ALL {
            assert_eq!(
                fake.run(&flag, mode, SECS_5),
                Ok("nestwork-setup: done".into())
            );
            let argv = std::fs::read(fake.file("argv")).unwrap();
            let argv: Vec<&[u8]> = argv.split(|b| *b == 0).filter(|a| !a.is_empty()).collect();
            let want = install::osascript_args(Uid::checked(me(), me()).unwrap(), mode);
            let want: Vec<&[u8]> = want.iter().map(|s| s.as_bytes()).collect();
            assert_eq!(argv, want, "{mode:?}");
            assert_eq!(argv.len(), 4);
            assert_eq!(argv[2], me().to_string().as_bytes());
            assert_eq!(argv[3], mode.word().as_bytes());
        }
        let env = std::fs::read_to_string(fake.file("env")).unwrap();
        assert!(env.contains("PATH=/usr/bin:/bin:/usr/sbin:/sbin"), "{env}");
        for leaked in ["HOME=", "USER=", "CARGO", "RUST"] {
            assert!(
                !env.lines().any(|l| l.starts_with(leaked)),
                "{leaked} in {env}"
            );
        }
    }

    #[test]
    fn bad_uid_is_refused_before_spawn() {
        let fake = Fake::new(r#"touch "$D/spawned"; echo 'nestwork-status 0'"#);
        let flag = AtomicBool::new(false);
        for (uid, own) in [(0, 0), (0, 501), (502, 501), (501, 0)] {
            let got = run_with(&fake.path, &flag, Mode::Grant, uid, own, SECS_5);
            assert!(
                matches!(got, Err(InstallError::InvalidUid(_))),
                "{uid}/{own}: {got:?}"
            );
        }
        assert!(!fake.file("spawned").exists());
        assert!(!flag.load(Ordering::Acquire));
    }

    #[test]
    fn cancel_is_cancelled_and_says_nothing_changed() {
        if me() == 0 {
            return;
        }
        let flag = AtomicBool::new(false);
        let fake = Fake::new("echo 'nestwork-status -128'; echo 'User canceled.'");
        let err = fake.run(&flag, Mode::Install, SECS_5).unwrap_err();
        assert_eq!(err, InstallError::Cancelled);
        assert_eq!(err.to_string(), "Nothing was changed.");
        // osascript failing outright with the cancel text on stderr.
        let fake = Fake::new("echo '0:12: execution error: User canceled. (-128)' >&2; exit 1");
        assert_eq!(
            fake.run(&flag, Mode::Install, SECS_5),
            Err(InstallError::Cancelled)
        );
        // Retry possible: the flag was released.
        assert!(!flag.load(Ordering::Acquire));
    }

    #[test]
    fn script_status_maps_through() {
        if me() == 0 {
            return;
        }
        let flag = AtomicBool::new(false);
        let fake = Fake::new(
            "printf 'nestwork-status 10\\nnestwork-setup: the download did not match\\n'",
        );
        assert_eq!(
            fake.run(&flag, Mode::Update, SECS_5),
            Err(InstallError::HashMismatch)
        );
    }

    #[test]
    fn deadline_kills_the_child_and_holds_the_guard_until_reaped() {
        if me() == 0 {
            return;
        }
        let flag = Arc::new(AtomicBool::new(false));
        let fake = Arc::new(Fake::new(r#"echo $$ > "$D/pid"; exec sleep 30"#));
        // Long enough for the fake to start (macOS checks a new executable on
        // its first run), far shorter than its 30 s sleep.
        let deadline = Duration::from_secs(3);
        let start = Instant::now();
        let timed_out = {
            let (fake, flag) = (fake.clone(), flag.clone());
            std::thread::spawn(move || fake.run(&flag, Mode::Start, deadline))
        };
        while !fake.file("pid").exists() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "fake never started"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // While the run that will time out is still going: no second prompt.
        assert_eq!(
            fake.run(&flag, Mode::Grant, SECS_5),
            Err(InstallError::InProgress)
        );
        let got = timed_out.join().unwrap();
        assert_eq!(got, Err(InstallError::Timeout { after: deadline }));
        assert!(
            got.unwrap_err()
                .to_string()
                .contains("may still be running")
        );
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
        // The guard is released only after the child was killed and reaped
        // (`wait_until` kills + waits before `run_with` returns and drops it):
        // by now the pid is gone and the flag is free.
        let pid = std::fs::read_to_string(fake.file("pid")).unwrap();
        let alive = Command::new("/bin/kill")
            .args(["-0", pid.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "child {pid} still running");
        assert!(!flag.load(Ordering::Acquire));
    }

    #[test]
    fn huge_output_is_truncated_without_hanging() {
        if me() == 0 {
            return;
        }
        let flag = AtomicBool::new(false);
        // 4 MiB on stdout after the status line, 4 MiB on stderr.
        let fake = Fake::new(
            "echo 'nestwork-status 14'
head -c 4194304 /dev/zero | tr '\\0' 'x'
head -c 4194304 /dev/zero | tr '\\0' 'y' >&2
echo",
        );
        let start = Instant::now();
        let got = fake.run(&flag, Mode::Grant, Duration::from_secs(20));
        assert!(start.elapsed() < Duration::from_secs(15));
        let Err(InstallError::OperatorFailed { detail }) = got else {
            panic!("{got:?}")
        };
        assert!(detail.len() < 1024, "{}", detail.len());
        // The capped reader keeps exactly the cap.
        let kept = read_capped(std::io::repeat(b'z').take(1 << 20), OUTPUT_CAP);
        assert_eq!(kept.len(), OUTPUT_CAP);
    }

    #[test]
    fn a_second_call_while_one_runs_is_refused_without_a_second_prompt() {
        if me() == 0 {
            return;
        }
        let fake = Arc::new(Fake::new(
            r#"echo x >> "$D/spawns"
while [ ! -e "$D/release" ]; do sleep 0.05; done
echo 'nestwork-status 0'"#,
        ));
        let flag = Arc::new(AtomicBool::new(false));
        let first = {
            let (fake, flag) = (fake.clone(), flag.clone());
            std::thread::spawn(move || fake.run(&flag, Mode::Install, Duration::from_secs(20)))
        };
        // Wait until the first prompt is up.
        let start = Instant::now();
        while !fake.file("spawns").exists() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "first run never started"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        for mode in Mode::ALL {
            assert_eq!(fake.run(&flag, mode, SECS_5), Err(InstallError::InProgress));
        }
        assert_eq!(
            InstallError::InProgress.to_string(),
            "A Rayfish setup is already in progress."
        );
        std::fs::write(fake.file("release"), "").unwrap();
        assert_eq!(first.join().unwrap(), Ok(String::new()));
        let spawns = std::fs::read_to_string(fake.file("spawns")).unwrap();
        assert_eq!(spawns.lines().count(), 1, "second prompt started");
        // Free again afterwards.
        assert_eq!(fake.run(&flag, Mode::Install, SECS_5), Ok(String::new()));
    }

    #[test]
    fn missing_osascript_is_a_spawn_error() {
        let flag = AtomicBool::new(false);
        let got = run_with(
            Path::new("/nonexistent/osascript"),
            &flag,
            Mode::Grant,
            me().max(1),
            me().max(1),
            SECS_5,
        );
        assert!(matches!(got, Err(InstallError::Spawn(_))), "{got:?}");
        assert!(!flag.load(Ordering::Acquire));
    }
}
