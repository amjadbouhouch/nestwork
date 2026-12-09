//! Per-user LaunchAgents (S-M4, macOS; Windows: [`windows`]): plist text for `app.nestwork.Nestwork.engine`
//! (`<app exe> --engine`) and `app.nestwork.Nestwork.app` (open at login), and
//! the `launchctl` argv. Pure; values XML-escaped; golden-tested.
//!
//! nest-app does the file and process work (`crates/nest-app/src/agents.rs`);
//! everything it decides on comes from here so it is tested on every OS.
//!
//! `launchctl` behaviour this relies on (observed on macOS 26.5.1, `launchctl`
//! is closed source; `man launchctl` documents no exit codes):
//! - `bootstrap gui/<uid> <plist>`: 0 loaded; **5** ("Bootstrap failed: 5:
//!   Input/output error") both when the label is already loaded *and* when the
//!   plist is missing or invalid, so 5 alone is not success: we then ask
//!   `print gui/<uid>/<label>` (0 = loaded, 113 = "Could not find service").
//! - `bootout gui/<uid>/<label>`: 0 removed (the job is stopped before it
//!   returns; an immediate `bootstrap` of the same label succeeds); **3**
//!   ("Boot-out failed: 3: No such process") when it was not loaded.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// Windows (X-WA1): the Run value for "Open at login", the engine's log and
/// when the tray app starts the engine. Pure; tested on every OS.
pub mod windows;

/// What "Open at login" passes the app, on macOS (the app agent, M-R3) and
/// Windows (the Run value): a start that opens no window
/// ([`crate::view::presence::LaunchKind`]).
pub const AUTOSTART_ARG: &str = windows::AUTOSTART_ARG;

/// Bundle id (plan-menubar §10); the labels below derive from it.
pub const BUNDLE_ID: &str = "app.nestwork.Nestwork";

/// The only `launchctl` we run (absolute: no PATH lookup).
pub const LAUNCHCTL: &str = "/bin/launchctl";

/// `launchctl bootstrap` exit status when the label is already loaded (and
/// also for a missing/invalid plist; see the module docs).
pub const BOOTSTRAP_EIO: i32 = 5;
/// `launchctl bootout` exit status when the label is not loaded (ESRCH).
pub const BOOTOUT_NOT_LOADED: i32 = 3;
/// `launchctl print` exit status when the label is not loaded.
pub const PRINT_NOT_FOUND: i32 = 113;

/// Shown when the app runs from an App Translocation path (a quarantined app
/// opened from Downloads): agents written there would point at a random
/// read-only mount that is gone after the next launch.
pub const TRANSLOCATED_MESSAGE: &str =
    "Move Nestwork to Applications first, then open it again from there.";

/// Largest plist we read back (ours are well under 2 KiB).
pub const MAX_PLIST_BYTES: u64 = 64 * 1024;

/// One of our two LaunchAgents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    /// The engine: `<app exe> --engine`, kept alive by launchd.
    Engine,
    /// The menu bar app at login ("Open at login").
    App,
}

impl Agent {
    pub const ALL: [Agent; 2] = [Agent::Engine, Agent::App];

    /// launchd label, also the plist file stem.
    pub fn label(self) -> &'static str {
        match self {
            Agent::Engine => "app.nestwork.Nestwork.engine",
            Agent::App => "app.nestwork.Nestwork.app",
        }
    }

    /// File name under `~/Library/LaunchAgents`.
    pub fn file_name(self) -> String {
        format!("{}.plist", self.label())
    }

    /// Log file name under [`log_dir`] (stdout and stderr both go there).
    pub fn log_name(self) -> &'static str {
        match self {
            Agent::Engine => "engine.log",
            Agent::App => "app.log",
        }
    }
}

/// `<home>/Library/LaunchAgents`.
pub fn launch_agents_dir(user_home: &Path) -> PathBuf {
    user_home.join("Library").join("LaunchAgents")
}

/// `<home>/Library/Logs/Nestwork`.
pub fn log_dir(user_home: &Path) -> PathBuf {
    user_home.join("Library").join("Logs").join("Nestwork")
}

/// Why a plist cannot be written for this path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlistError {
    /// Not UTF-8: a plist `<string>` cannot hold it.
    NotUtf8(PathBuf),
    /// Not absolute: launchd needs an absolute program path.
    NotAbsolute(PathBuf),
    /// A character XML 1.0 cannot carry at all (C0 controls other than tab,
    /// LF, CR; U+FFFE/U+FFFF).
    BadChar(PathBuf),
}

impl std::fmt::Display for PlistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlistError::NotUtf8(p) => write!(f, "path is not UTF-8: {}", p.display()),
            PlistError::NotAbsolute(p) => write!(f, "path is not absolute: {}", p.display()),
            PlistError::BadChar(p) => {
                write!(f, "path has a control character: {:?}", p.display())
            }
        }
    }
}

impl std::error::Error for PlistError {}

fn xml_ok(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{FFFE}' && c != '\u{FFFF}')
}

fn checked(p: &Path) -> Result<&str, PlistError> {
    let s = p.to_str().ok_or_else(|| PlistError::NotUtf8(p.into()))?;
    if !p.is_absolute() {
        return Err(PlistError::NotAbsolute(p.into()));
    }
    if !s.chars().all(xml_ok) {
        return Err(PlistError::BadChar(p.into()));
    }
    Ok(s)
}

/// Escape text for an XML element body (`<string>`): `&`, `<`, `>`, and both
/// quotes (harmless in a body, so one rule for every value).
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Reverse of [`xml_escape`] for the five predefined entities. Anything else
/// after `&` (numeric refs included) → `None`: we never write those.
pub fn xml_unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let (ent, c) = [
            ("&amp;", '&'),
            ("&lt;", '<'),
            ("&gt;", '>'),
            ("&quot;", '"'),
            ("&apos;", '\''),
        ]
        .into_iter()
        .find(|(e, _)| rest.starts_with(e))?;
        out.push(c);
        rest = &rest[ent.len()..];
    }
    out.push_str(rest);
    Some(out)
}

/// The plist text for `agent`, running `exe` (the app's own executable),
/// logging to `logs` (from [`log_dir`]).
///
/// Engine: `ProgramArguments=[exe, --engine]`, `RunAtLoad`,
/// `KeepAlive {SuccessfulExit=false}` (restart after a crash, not after a
/// clean exit such as "engine already running"), `ProcessType=Background`.
/// App: `ProgramArguments=[exe, --autostart]` (M-R3: a login start opens no
/// window; agents written before have no argument and are rewritten by
/// `repair` as stale), `RunAtLoad` only (no KeepAlive: "Quit Nestwork" must
/// stay quit).
pub fn plist(agent: Agent, exe: &Path, logs: &Path) -> Result<String, PlistError> {
    let exe = xml_escape(checked(exe)?);
    let log = logs.join(agent.log_name());
    let log = xml_escape(checked(&log)?);
    let label = agent.label();
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    s.push_str(&format!("\t<key>Label</key>\n\t<string>{label}</string>\n"));
    s.push_str("\t<key>ProgramArguments</key>\n\t<array>\n");
    s.push_str(&format!("\t\t<string>{exe}</string>\n"));
    match agent {
        Agent::Engine => s.push_str("\t\t<string>--engine</string>\n"),
        Agent::App => s.push_str(&format!("\t\t<string>{AUTOSTART_ARG}</string>\n")),
    }
    s.push_str("\t</array>\n\t<key>RunAtLoad</key>\n\t<true/>\n");
    if agent == Agent::Engine {
        s.push_str(
            "\t<key>KeepAlive</key>\n\t<dict>\n\
             \t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n\
             \t<key>ProcessType</key>\n\t<string>Background</string>\n",
        );
    }
    s.push_str(&format!(
        "\t<key>StandardOutPath</key>\n\t<string>{log}</string>\n\
         \t<key>StandardErrorPath</key>\n\t<string>{log}</string>\n"
    ));
    s.push_str("</dict>\n</plist>\n");
    Ok(s)
}

/// What is at an agent's plist path, compared with what we would write now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlistState {
    /// No file.
    Missing,
    /// Ours, byte-for-byte what [`plist`] gives for the current exe.
    Current,
    /// Ours (our label) but different: the app moved, or an older version
    /// wrote it. `exe` is its first `ProgramArguments` entry, if readable.
    Stale { exe: Option<String> },
    /// Not ours (another label, or not a plist we can read): never touched.
    Foreign,
}

impl PlistState {
    /// Ours (current or stale): we may rewrite or remove it.
    pub fn is_ours(&self) -> bool {
        matches!(self, PlistState::Current | PlistState::Stale { .. })
    }
}

/// Text of the first `<string>` after `<key>{key}</key>` (whitespace between
/// allowed), unescaped.
fn string_after_key(text: &str, key: &str) -> Option<String> {
    let k = format!("<key>{key}</key>");
    let rest = text[text.find(&k)? + k.len()..].trim_start();
    let rest = rest.strip_prefix("<string>")?;
    xml_unescape(&rest[..rest.find("</string>")?])
}

/// First `ProgramArguments` entry.
fn program(text: &str) -> Option<String> {
    let k = "<key>ProgramArguments</key>";
    let rest = text[text.find(k)? + k.len()..].trim_start();
    let rest = rest.strip_prefix("<array>")?.trim_start();
    let rest = rest.strip_prefix("<string>")?;
    xml_unescape(&rest[..rest.find("</string>")?])
}

/// Classify `existing` (the file's bytes, `None` = no file) against
/// `expected` (from [`plist`]). Only the `Label` decides "ours".
pub fn classify(agent: Agent, existing: Option<&[u8]>, expected: &str) -> PlistState {
    let Some(bytes) = existing else {
        return PlistState::Missing;
    };
    if bytes == expected.as_bytes() {
        return PlistState::Current;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return PlistState::Foreign;
    };
    if string_after_key(text, "Label").as_deref() != Some(agent.label()) {
        return PlistState::Foreign;
    }
    PlistState::Stale { exe: program(text) }
}

/// The `gui/<uid>` domain of the logged-in user.
pub fn domain(uid: u32) -> String {
    format!("gui/{uid}")
}

/// `launchctl bootstrap gui/<uid> <plist>`.
pub fn bootstrap_argv(uid: u32, plist: &Path) -> Vec<OsString> {
    vec!["bootstrap".into(), domain(uid).into(), plist.into()]
}

/// `launchctl bootout gui/<uid>/<label>`.
pub fn bootout_argv(uid: u32, agent: Agent) -> Vec<OsString> {
    vec![
        "bootout".into(),
        format!("{}/{}", domain(uid), agent.label()).into(),
    ]
}

/// `launchctl print gui/<uid>/<label>` (is it loaded?).
pub fn print_argv(uid: u32, agent: Agent) -> Vec<OsString> {
    vec![
        "print".into(),
        format!("{}/{}", domain(uid), agent.label()).into(),
    ]
}

/// What to do after `launchctl bootstrap` exited with `code` (`None`: killed
/// by a signal or our deadline).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapNext {
    Done,
    /// 5: already loaded or a bad plist; `print` decides.
    CheckLoaded,
    Failed,
}

pub fn after_bootstrap(code: Option<i32>) -> BootstrapNext {
    match code {
        Some(0) => BootstrapNext::Done,
        Some(BOOTSTRAP_EIO) => BootstrapNext::CheckLoaded,
        _ => BootstrapNext::Failed,
    }
}

/// `launchctl bootout` exit `code` → success? Not loaded counts as success.
pub fn bootout_ok(code: Option<i32>) -> bool {
    matches!(code, Some(0 | BOOTOUT_NOT_LOADED))
}

/// `launchctl print` exit `code` → loaded? `None`: neither 0 nor 113 (an
/// error we cannot read as yes or no).
pub fn print_loaded(code: Option<i32>) -> Option<bool> {
    match code {
        Some(0) => Some(true),
        Some(PRINT_NOT_FOUND) => Some(false),
        _ => None,
    }
}

/// The exe runs from an App Translocation mount
/// (`/private/var/folders/…/AppTranslocation/…`, also seen as `/var/folders`).
pub fn is_translocated(exe: &Path) -> bool {
    let names: Vec<_> = exe
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect();
    let under_folders =
        names.starts_with(&["private".as_ref(), "var".as_ref(), "folders".as_ref()])
            || names.starts_with(&["var".as_ref(), "folders".as_ref()]);
    under_folders && names.iter().any(|n| *n == "AppTranslocation")
}

/// The exe is the main executable of an app bundle
/// (`…/<Name>.app/Contents/MacOS/<exe>`). Only such an exe repairs agents on
/// start: a `cargo run` build must not repoint the installed app's agents.
pub fn is_bundle_exe(exe: &Path) -> bool {
    let mut up = exe.ancestors().skip(1);
    let (Some(macos), Some(contents), Some(app)) = (up.next(), up.next(), up.next()) else {
        return false;
    };
    macos.file_name().is_some_and(|n| n == "MacOS")
        && contents.file_name().is_some_and(|n| n == "Contents")
        && app.extension().is_some_and(|e| e == "app")
}

// LaunchAgent plists hold macOS paths; Windows autostart comes with X-WA1.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const EXE: &str = "/Applications/Nestwork.app/Contents/MacOS/Nestwork";
    const LOGS: &str = "/Users/u/Library/Logs/Nestwork";

    const ENGINE_GOLDEN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>app.nestwork.Nestwork.engine</string>
	<key>ProgramArguments</key>
	<array>
		<string>/Applications/Nestwork.app/Contents/MacOS/Nestwork</string>
		<string>--engine</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ProcessType</key>
	<string>Background</string>
	<key>StandardOutPath</key>
	<string>/Users/u/Library/Logs/Nestwork/engine.log</string>
	<key>StandardErrorPath</key>
	<string>/Users/u/Library/Logs/Nestwork/engine.log</string>
</dict>
</plist>
"#;

    const APP_GOLDEN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>app.nestwork.Nestwork.app</string>
	<key>ProgramArguments</key>
	<array>
		<string>/Applications/Nestwork.app/Contents/MacOS/Nestwork</string>
		<string>--autostart</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>StandardOutPath</key>
	<string>/Users/u/Library/Logs/Nestwork/app.log</string>
	<key>StandardErrorPath</key>
	<string>/Users/u/Library/Logs/Nestwork/app.log</string>
</dict>
</plist>
"#;

    #[test]
    fn engine_plist_golden() {
        assert_eq!(
            plist(Agent::Engine, Path::new(EXE), Path::new(LOGS)).unwrap(),
            ENGINE_GOLDEN
        );
    }

    #[test]
    fn app_plist_golden() {
        assert_eq!(
            plist(Agent::App, Path::new(EXE), Path::new(LOGS)).unwrap(),
            APP_GOLDEN
        );
    }

    #[test]
    fn labels_and_paths() {
        assert!(Agent::Engine.label().starts_with(BUNDLE_ID));
        assert!(Agent::App.label().starts_with(BUNDLE_ID));
        assert_eq!(
            Agent::Engine.file_name(),
            "app.nestwork.Nestwork.engine.plist"
        );
        assert_eq!(
            launch_agents_dir(Path::new("/Users/u")),
            Path::new("/Users/u/Library/LaunchAgents")
        );
        assert_eq!(log_dir(Path::new("/Users/u")), Path::new(LOGS));
    }

    #[test]
    fn hostile_exe_path_is_escaped_and_round_trips() {
        let exe = r#"/Users/u/A & B <x> "q" 'y'/Nest work.app/Contents/MacOS/Nestwork"#;
        let text = plist(Agent::Engine, Path::new(exe), Path::new(LOGS)).unwrap();
        assert!(text.contains(
            "<string>/Users/u/A &amp; B &lt;x&gt; &quot;q&quot; &apos;y&apos;/Nest work.app/Contents/MacOS/Nestwork</string>"
        ));
        // No raw `&`/`<` other than entities and tags.
        assert!(!text.contains("A & B") && !text.contains("<x>"));
        // Read back: ours, and the exe comes back unescaped.
        let other = plist(Agent::Engine, Path::new(EXE), Path::new(LOGS)).unwrap();
        assert_eq!(
            classify(Agent::Engine, Some(text.as_bytes()), &other),
            PlistState::Stale {
                exe: Some(exe.to_owned())
            }
        );
        assert_eq!(
            classify(Agent::Engine, Some(text.as_bytes()), &text),
            PlistState::Current
        );
    }

    #[test]
    fn unwritable_paths_are_refused() {
        use std::os::unix::ffi::OsStrExt;
        let logs = Path::new(LOGS);
        assert!(matches!(
            plist(Agent::App, Path::new("Nestwork"), logs),
            Err(PlistError::NotAbsolute(_))
        ));
        assert!(matches!(
            plist(Agent::App, Path::new("/A\u{1}/Nestwork"), logs),
            Err(PlistError::BadChar(_))
        ));
        let bad = std::ffi::OsStr::from_bytes(b"/A\xff/Nestwork");
        assert!(matches!(
            plist(Agent::App, Path::new(bad), logs),
            Err(PlistError::NotUtf8(_))
        ));
        // Logs path is checked too.
        assert!(matches!(
            plist(Agent::App, Path::new(EXE), Path::new("/L\u{7}")),
            Err(PlistError::BadChar(_))
        ));
    }

    #[test]
    fn unescape_rejects_entities_we_never_write() {
        assert_eq!(xml_unescape("a&amp;b&lt;").as_deref(), Some("a&b<"));
        assert_eq!(xml_unescape("&#38;"), None);
        assert_eq!(xml_unescape("a & b"), None);
    }

    #[test]
    fn classify_missing_current_stale_foreign() {
        let now = plist(Agent::Engine, Path::new(EXE), Path::new(LOGS)).unwrap();
        assert_eq!(classify(Agent::Engine, None, &now), PlistState::Missing);
        assert_eq!(
            classify(Agent::Engine, Some(now.as_bytes()), &now),
            PlistState::Current
        );
        let moved = plist(
            Agent::Engine,
            Path::new("/Users/u/Desktop/Nestwork.app/Contents/MacOS/Nestwork"),
            Path::new(LOGS),
        )
        .unwrap();
        assert_eq!(
            classify(Agent::Engine, Some(moved.as_bytes()), &now),
            PlistState::Stale {
                exe: Some("/Users/u/Desktop/Nestwork.app/Contents/MacOS/Nestwork".into())
            }
        );
        // The app agent's file at the engine path: another label → foreign.
        let app = plist(Agent::App, Path::new(EXE), Path::new(LOGS)).unwrap();
        assert_eq!(
            classify(Agent::Engine, Some(app.as_bytes()), &now),
            PlistState::Foreign
        );
        assert_eq!(
            classify(Agent::Engine, Some(b"\xff\xfe"), &now),
            PlistState::Foreign
        );
        assert_eq!(
            classify(Agent::Engine, Some(b"<plist/>"), &now),
            PlistState::Foreign
        );
        // Hand-edited but still our label → stale (we may rewrite it).
        let edited = now.replace("<true/>", "<false/>");
        assert!(classify(Agent::Engine, Some(edited.as_bytes()), &now).is_ours());
        // Label that merely contains ours → foreign.
        let longer = now.replace(
            "<string>app.nestwork.Nestwork.engine</string>",
            "<string>app.nestwork.Nestwork.engine.x</string>",
        );
        assert_eq!(
            classify(Agent::Engine, Some(longer.as_bytes()), &now),
            PlistState::Foreign
        );
    }

    #[test]
    fn launchctl_argv() {
        let p = Path::new("/Users/u/Library/LaunchAgents/app.nestwork.Nestwork.engine.plist");
        assert_eq!(
            bootstrap_argv(501, p),
            vec![
                OsString::from("bootstrap"),
                "gui/501".into(),
                p.as_os_str().to_owned()
            ]
        );
        assert_eq!(
            bootout_argv(501, Agent::Engine),
            vec![
                OsString::from("bootout"),
                "gui/501/app.nestwork.Nestwork.engine".into()
            ]
        );
        assert_eq!(
            print_argv(501, Agent::App),
            vec![
                OsString::from("print"),
                "gui/501/app.nestwork.Nestwork.app".into()
            ]
        );
    }

    #[test]
    fn launchctl_exit_codes() {
        assert_eq!(after_bootstrap(Some(0)), BootstrapNext::Done);
        assert_eq!(after_bootstrap(Some(5)), BootstrapNext::CheckLoaded);
        assert_eq!(after_bootstrap(Some(1)), BootstrapNext::Failed);
        assert_eq!(after_bootstrap(None), BootstrapNext::Failed);
        assert!(bootout_ok(Some(0)) && bootout_ok(Some(3)));
        assert!(!bootout_ok(Some(5)) && !bootout_ok(None));
        assert_eq!(print_loaded(Some(0)), Some(true));
        assert_eq!(print_loaded(Some(113)), Some(false));
        assert_eq!(print_loaded(Some(1)), None);
        assert_eq!(print_loaded(None), None);
    }

    #[test]
    fn translocated_paths() {
        assert!(is_translocated(Path::new(
            "/private/var/folders/xy/abc123/T/AppTranslocation/0A1B-2C3D/d/Nestwork.app/Contents/MacOS/Nestwork"
        )));
        assert!(is_translocated(Path::new(
            "/var/folders/xy/abc/T/AppTranslocation/X/d/Nestwork.app/Contents/MacOS/Nestwork"
        )));
        assert!(!is_translocated(Path::new(EXE)));
        assert!(!is_translocated(Path::new(
            "/Users/u/AppTranslocation/Nestwork.app/Contents/MacOS/Nestwork"
        )));
        assert!(!is_translocated(Path::new(
            "/private/var/folders/xy/T/NotAppTranslocation/Nestwork"
        )));
    }

    /// An app agent written before M-R3 (no `--autostart`) is ours but stale,
    /// so `repair` rewrites it; the engine agent is unchanged.
    #[test]
    fn app_agent_without_autostart_is_stale() {
        let old = APP_GOLDEN.replace("\t\t<string>--autostart</string>\n", "");
        assert_ne!(old, APP_GOLDEN);
        let now = plist(Agent::App, Path::new(EXE), Path::new(LOGS)).unwrap();
        assert_eq!(
            classify(Agent::App, Some(old.as_bytes()), &now),
            PlistState::Stale {
                exe: Some(EXE.into())
            }
        );
        assert!(!ENGINE_GOLDEN.contains(AUTOSTART_ARG));
    }

    #[test]
    fn bundle_exe_detection() {
        assert!(is_bundle_exe(Path::new(EXE)));
        assert!(is_bundle_exe(Path::new(
            "/Users/u/My Apps/Nestwork.app/Contents/MacOS/Nestwork"
        )));
        assert!(!is_bundle_exe(Path::new(
            "/Users/u/nestwork/target/debug/nestwork-app"
        )));
        assert!(!is_bundle_exe(Path::new("/Contents/MacOS/Nestwork")));
        assert!(!is_bundle_exe(Path::new("Nestwork")));
    }
}
