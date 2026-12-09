//! Main window ("Open Nestwork…", M-R2): the window itself and its four
//! commands. All logic (what the list shows, every text, argument checks,
//! one ping per device) is `nest_ui::view::main_window`; this file is the
//! Tauri glue.
//!
//! Live data: the window reads nothing on its own and has no timer. The
//! tray's `refresh` ([`crate::tray`]), which runs on every live reading,
//! idle check, toggle and ping result, calls [`publish`] with the menu's own
//! input; a changed view goes to the page through the `Channel` the page
//! handed over in `main_subscribe`. Channel messages need no capability
//! (only the channel's own data fetch is exempt from the ACL,
//! tauri-2.12.7 src/webview/mod.rs:2075-2082); the page can call only the
//! four `main_*` commands, granted to this window alone in
//! `capabilities/main.json`, and each command checks the calling window's
//! label as well.
//!
//! The page sends ids, never text that is copied or sent to Rayfish: a
//! device key (a full endpoint id, checked in nest-ui), a copy kind and an
//! index. The copied text comes from the view Rust built; the machine to
//! ping from the reading.

use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use nest_core::ray::RayClient;
use nest_core::ray::model::Overview;
use nest_ui::view::main_window::{
    AddTarget, CopyKind, MainPush, MainView, PING_INTERVAL, PING_PROBES, Page, PingRefused, Pings,
    WINDOW_LABEL, WINDOW_TITLE, ping_error, ping_limit, ping_target, ping_timed_out,
};
use nest_ui::view::{MenuInput, OpenKind};
use tauri::ipc::Channel;
use tauri::{
    AppHandle, Manager, Runtime, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
    WindowEvent,
};

use crate::actions;
use crate::commands::{invite, setup};

/// The window's fixed label (and the only one its commands answer).
pub const LABEL: &str = WINDOW_LABEL;

/// Its page, from `ui/`.
const PAGE: &str = "main.html";

/// Tauri state of the main window (managed from the start, by `tray::create`).
#[derive(Default)]
pub struct MainWindow {
    inner: Mutex<Inner>,
    pings: Mutex<Pings>,
}

#[derive(Default)]
struct Inner {
    /// The open page's channel (set by `main_subscribe`).
    channel: Option<Channel<MainPush>>,
    /// The page to show (the menu row that opened the window).
    page: Option<Page>,
    /// The newest view (what Copy and Add read); only while a page listens.
    view: Option<MainView>,
    /// The reading it was built from (what Ping looks up).
    overview: Option<Overview>,
    /// The view last sent through `channel`.
    sent: Option<MainView>,
}

impl MainWindow {
    pub fn new() -> Self {
        Self::default()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Open the main window on `page`, or bring it to the front on that page
/// when it is open (one window only).
pub fn open_window<R: Runtime>(app: &AppHandle<R>, page: Page) {
    let Some(mw) = app.try_state::<MainWindow>() else {
        return;
    };
    if let Some(w) = app.get_webview_window(LABEL) {
        let channel = {
            let mut inner = lock(&mw.inner);
            inner.page = Some(page);
            inner.channel.clone()
        };
        if let Some(ch) = channel {
            let _ = ch.send(MainPush::Show { page });
        }
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    {
        let mut inner = lock(&mw.inner);
        *inner = Inner {
            page: Some(page),
            ..Inner::default()
        };
    }
    let built = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(PAGE.into()))
        .title(WINDOW_TITLE)
        .inner_size(880.0, 580.0)
        .min_inner_size(640.0, 420.0)
        .resizable(true)
        .focused(true)
        .build();
    match built {
        Ok(w) => {
            // A menu bar app is not active when its menu is clicked; bring
            // the new window to the front.
            let _ = w.set_focus();
            let handle = app.clone();
            w.on_window_event(move |event| match event {
                WindowEvent::Destroyed => {
                    if let Some(mw) = handle.try_state::<MainWindow>() {
                        *lock(&mw.inner) = Inner::default();
                        lock(&mw.pings).window_closed(Instant::now());
                    }
                }
                // Back in front: check the idle devices again, as when the
                // menu opens (same limits: once a minute per device, four
                // at a time), so an open window does not drift to
                // "Not checked".
                WindowEvent::Focused(true) => crate::tray::menu_opened(&handle),
                _ => {}
            });
        }
        Err(e) => eprintln!("Nestwork: cannot open the Nestwork window: {e}"),
    }
}

/// Send the view for the menu's `input` to the page, if one listens and the
/// view changed. Called by the tray on every refresh (main thread).
pub fn publish<R: Runtime>(app: &AppHandle<R>, input: &MenuInput) {
    let Some(mw) = app.try_state::<MainWindow>() else {
        return;
    };
    if lock(&mw.inner).channel.is_none() {
        return;
    }
    let now = Instant::now();
    let view = {
        let mut pings = lock(&mw.pings);
        pings.prune(input.engine.overview(), now);
        MainView::build(input, &pings, now)
    };
    let send = {
        let mut inner = lock(&mw.inner);
        inner.overview = input.engine.overview().cloned();
        inner.view = Some(view.clone());
        match &inner.channel {
            Some(ch) if inner.sent.as_ref() != Some(&view) => {
                let ch = ch.clone();
                inner.sent = Some(view.clone());
                Some(ch)
            }
            _ => None,
        }
    };
    if let Some(ch) = send {
        let _ = ch.send(MainPush::View {
            view: Box::new(view),
        });
    }
}

/// Refuse a call from any window but the main window.
fn check_window(label: &str) -> Result<(), String> {
    if label == LABEL {
        Ok(())
    } else {
        Err("This window may not use the Nestwork window's commands.".to_owned())
    }
}

/// The page is ready: from now on it gets the view through `channel`
/// (a reload replaces the old one). Sends the page to show, then the view;
/// the idle devices are checked as when the menu opens.
#[tauri::command]
pub fn main_subscribe<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    channel: Channel<MainPush>,
) -> Result<(), String> {
    check_window(window.label())?;
    let page = {
        let mut inner = lock(&state.inner);
        inner.channel = Some(channel.clone());
        inner.sent = None;
        inner.page.unwrap_or(Page::Devices)
    };
    let _ = channel.send(MainPush::Show { page });
    crate::tray::refresh(&app);
    crate::tray::menu_opened(&app);
    Ok(())
}

/// Ping the device with this key (a full endpoint id): [`PING_PROBES`]
/// probes in one Rayfish `Ping` request, in the background. A click while
/// that device's ping runs does nothing; a click while four run is refused
/// and the device says so. Results come with the view.
#[tauri::command]
pub fn main_ping<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    device: String,
) -> Result<(), String> {
    check_window(window.label())?;
    let machine = {
        let inner = lock(&state.inner);
        ping_target(inner.overview.as_ref(), &device)?.clone()
    };
    // The lock is released before `refresh`, which runs at once on the main
    // thread (where this command runs) and reads the pings.
    let started = lock(&state.pings).start(&machine.endpoint_id, Instant::now());
    let ticket = match started {
        Ok(ticket) => ticket,
        Err(PingRefused::AlreadyRunning) => return Ok(()),
        // The device's ping area now says why.
        Err(PingRefused::TooMany) => {
            crate::tray::refresh(&app);
            return Ok(());
        }
    };
    crate::tray::refresh(&app);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let client = RayClient::from_env();
        let ping = client.ping_machine(&machine, PING_PROBES, PING_INTERVAL);
        // The client ends the exchange within the same limit; this one
        // bounds it whatever the client does.
        let result = match tokio::time::timeout(ping_limit(), ping).await {
            Ok(Ok(report)) => Ok(report),
            Ok(Err(e)) => Err(ping_error(&e)),
            Err(_) => Err(ping_timed_out()),
        };
        if let Some(mw) = handle.try_state::<MainWindow>() {
            lock(&mw.pings).finish(&machine.endpoint_id, ticket, result);
        }
        crate::tray::refresh(&handle);
    });
    Ok(())
}

/// Copy a device's `.ray` name (`what == "name"`) or IPv6 address
/// (`"ipv6"`; anything else is refused when the arguments are read) on its
/// network number `index`, exactly as the view shows it.
#[tauri::command]
pub async fn main_copy<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
    device: String,
    what: CopyKind,
    index: u32,
) -> Result<(), String> {
    check_window(window.label())?;
    let text = {
        let inner = lock(&state.inner);
        let view = inner
            .view
            .as_ref()
            .ok_or_else(|| "Nothing to copy yet.".to_owned())?;
        view.copy_text(&device, what, index as usize)?
    };
    actions::copy_text(text)
        .await
        .map_err(|_| "The clipboard could not be written.".to_owned())
}

/// The Add-a-device page's button: the invite window when this computer is
/// on a network, the join window when it is on none (Rust decides from the view).
#[tauri::command]
pub fn main_add_device<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    state: State<'_, MainWindow>,
) -> Result<(), String> {
    check_window(window.label())?;
    let target = lock(&state.inner)
        .view
        .as_ref()
        .and_then(MainView::add_target);
    let target = target.ok_or_else(|| "Nestwork cannot read Rayfish's status now.".to_owned())?;
    let handle = app.clone();
    // Windows are made on the main thread, as from a menu click.
    app.run_on_main_thread(move || match target {
        AddTarget::Invite => invite::open_window(&handle),
        AddTarget::Join => setup::open(&handle, OpenKind::JoinNetwork),
    })
    .map_err(|_| "The window could not be opened.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPABILITY: &str = include_str!("../../capabilities/main.json");
    const BUILD_RS: &str = include_str!("../../build.rs");
    const MOD_RS: &str = include_str!("mod.rs");
    const HTML: &str = include_str!("../../ui/main.html");
    const JS: &str = include_str!("../../ui/main.js");
    const COMMANDS: [&str; 4] = [
        "main_subscribe",
        "main_ping",
        "main_copy",
        "main_add_device",
    ];

    /// The SVG namespace name the chart is made in: an identifier, never
    /// loaded.
    const SVG_NS: &str = "http://www.w3.org/2000/svg";

    #[test]
    fn only_the_main_window_may_call() {
        assert!(check_window("main").is_ok());
        for other in ["invite", "approvals", "setup", "join", "", "main2", "Main"] {
            assert!(check_window(other).is_err(), "{other:?}");
        }
    }

    /// The capability grants exactly our four commands, to our window only;
    /// each is in `APP_COMMANDS` and the handler.
    #[test]
    fn capability_is_scoped_to_this_window_and_these_commands() {
        let compact: String = CAPABILITY.split_whitespace().collect();
        assert!(compact.contains(r#""windows":["main"]"#), "{CAPABILITY}");
        let list = CAPABILITY
            .split_once(r#""permissions""#)
            .and_then(|(_, rest)| rest.split_once('['))
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(list, _)| list)
            .expect("permissions list");
        let granted: Vec<&str> = list.split('"').skip(1).step_by(2).collect();
        let want: Vec<String> = COMMANDS
            .iter()
            .map(|c| format!("allow-{}", c.replace('_', "-")))
            .collect();
        assert_eq!(granted, want, "no other permission, no core:/plugin grants");
        for c in COMMANDS {
            assert!(
                BUILD_RS.contains(&format!("\"{c}\"")),
                "{c} missing from APP_COMMANDS"
            );
            assert!(
                MOD_RS.contains(&format!("main_window::{c}")),
                "{c} missing from the handler"
            );
        }
    }

    /// No other window's capability grants these commands.
    #[test]
    fn no_other_capability_grants_them() {
        for other in [
            include_str!("../../capabilities/default.json"),
            include_str!("../../capabilities/invite.json"),
            include_str!("../../capabilities/approvals.json"),
            include_str!("../../capabilities/setup.json"),
            include_str!("../../capabilities/join.json"),
        ] {
            assert!(!other.contains("allow-main-"), "{other}");
        }
    }

    /// Page rules: no inline script or style (CSP `default-src 'self'`), no
    /// remote URL, peer text only through `textContent`.
    #[test]
    fn page_follows_the_webview_rules() {
        assert!(HTML.contains(r#"<script src="main.js"></script>"#));
        assert!(HTML.contains(r#"content="default-src 'self'""#));
        assert!(!HTML.contains("<script>"), "no inline script");
        assert!(!HTML.contains("<style"), "no inline style");
        assert!(!HTML.contains("style="), "no style attributes");
        let js = JS.replace(SVG_NS, "");
        for page in [HTML, js.as_str()] {
            assert!(
                !page.contains("http:") && !page.contains("https:"),
                "no remote URL"
            );
        }
        for sink in [
            "innerHTML",
            "outerHTML",
            "insertAdjacentHTML",
            "document.write",
            "eval(",
            "setAttribute('style'",
            "setAttribute('on",
            ".style.",
            "Function(",
            ".href",
            ".src",
        ] {
            assert!(!JS.contains(sink), "{sink}");
        }
        for c in COMMANDS {
            assert!(JS.contains(&format!("'{c}'")), "{c} not used by the page");
        }
    }
}
