//! Setup flow command handlers (S-M6; the Add a device page's since M-R4)
//! against a fake Rayfish and a fake
//! host (no admin prompt, no launchctl, no window).

use std::collections::VecDeque;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use nest_core::ray::RayClient;
use nest_core::ray::mutate::SocketOwner;
use nest_testkit::fake_ray::{
    Auth, FakeRay, FakeStatus, Kind, RayMessage, RayRole, Reply, invite_code, network,
};
use nest_ui::setup::flow::Screen;
use nest_ui::setup::{Arch, ServiceFacts, SocketFact};

use super::*;

/// What the fake host's steps do; counts every call.
#[derive(Default)]
struct FakeHost {
    app_installed: bool,
    /// Replaces the real probe when set (e.g. "not installed").
    probe: Mutex<Option<RayProbe>>,
    prompts: Mutex<Vec<Mode>>,
    prompt_results: Mutex<VecDeque<Result<String, InstallError>>>,
    prompt_delay: Duration,
    engine_results: Mutex<VecDeque<Result<(), String>>>,
    engine_calls: AtomicUsize,
    detections: AtomicUsize,
    app_opens: AtomicUsize,
}

impl Host for FakeHost {
    fn facts(&self, probe: RayProbe, refusal: Option<Refusal>) -> SetupFacts {
        self.detections.fetch_add(1, Ordering::SeqCst);
        let probe = self.probe.lock().unwrap().clone().unwrap_or(probe);
        let installed = !matches!(probe, RayProbe::NotRunning);
        SetupFacts {
            app_installed: self.app_installed,
            service: installed.then(|| ServiceFacts {
                program: Some("/usr/local/bin/ray".into()),
                safe: true,
            }),
            socket: if installed {
                SocketFact::Root
            } else {
                SocketFact::Missing
            },
            probe,
            refusal,
            arch: Arch::Aarch64,
        }
    }

    fn privileged(&self, mode: Mode) -> Result<String, InstallError> {
        self.prompts.lock().unwrap().push(mode);
        std::thread::sleep(self.prompt_delay);
        self.prompt_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(String::new()))
    }

    fn install_engine(&self) -> Result<(), String> {
        self.engine_calls.fetch_add(1, Ordering::SeqCst);
        self.engine_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(()))
    }

    fn open_rayfish_app(&self) -> Result<(), String> {
        self.app_opens.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A fake Rayfish of the pinned version, on no network.
fn fake_ray() -> FakeRay {
    let ray = FakeRay::start();
    let mut status = FakeStatus::new(1);
    status.daemon_version = nest_ui::install::RAYFISH_VERSION.into();
    ray.on(Kind::status(), Reply::status(status));
    ray
}

fn admin(ray: &FakeRay) -> RayAdmin {
    RayAdmin::new(RayClient::new(ray.socket())).with_socket_owner(SocketOwner::CurrentUser)
}

/// A core with the main window's Add a device page shown (its flow open).
fn core_with(ray: &FakeRay, host: FakeHost) -> Core<FakeHost> {
    let core = Core::new(host, admin(ray));
    core.opened(Entry::AddDevice);
    core
}

fn join_kind() -> Kind {
    Kind::of(&RayMessage::Join {
        network_key: String::new(),
        name: None,
        hostname: None,
        transport: None,
        invite: None,
        coordinator: None,
        auto_accept_firewall: false,
        auto_accept_files: false,
    })
}

fn step(v: &View) -> String {
    match &v.screen {
        Screen::Checking => "checking".into(),
        Screen::Rayfish { mode, button, .. } => {
            format!(
                "{mode}{}",
                if button.is_some() { "" } else { ":check-only" }
            )
        }
        Screen::RayfishApp { .. } => "app".into(),
        Screen::Blocked { .. } => "blocked".into(),
        Screen::Network { .. } => "network".into(),
        Screen::Engine { failed } => format!("engine{}", if *failed { ":failed" } else { "" }),
        Screen::Done { .. } => "done".into(),
    }
}

fn message(v: &View) -> String {
    v.message
        .as_ref()
        .map(|l| l.text.clone())
        .unwrap_or_default()
}

/// Wait (bounded) until `f` holds.
async fn until(within: Duration, mut f: impl FnMut() -> bool) {
    let end = tokio::time::Instant::now() + within;
    while !f() {
        assert!(tokio::time::Instant::now() < end, "not within {within:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// -- the boundary -------------------------------------------------------------

#[tokio::test]
async fn other_windows_are_refused_and_nothing_runs() {
    let ray = fake_ray();
    let core = core_with(&ray, FakeHost::default());
    let code = invite_code(7, 8, 9);
    for label in ["invite", "approvals", "join", "", "setup2", "Main"] {
        assert_eq!(core.view(label).unwrap_err(), REFUSED);
        assert_eq!(core.check(label).await.unwrap_err(), REFUSED);
        assert_eq!(core.rayfish(label).await.unwrap_err(), REFUSED);
        assert_eq!(
            core.create(label, "home".into()).await.unwrap_err(),
            REFUSED
        );
        let e = core.join(label, code.clone()).await.unwrap_err();
        assert_eq!(e, REFUSED);
        assert_eq!(core.engine(label).await.unwrap_err(), REFUSED);
        assert_eq!(core.open_rayfish(label).await.unwrap_err(), REFUSED);
    }
    assert!(ray.take_requests().is_empty());
    let host = &core.inner.host;
    assert!(host.prompts.lock().unwrap().is_empty());
    assert_eq!(host.detections.load(Ordering::SeqCst), 0);
    assert_eq!(host.engine_calls.load(Ordering::SeqCst), 0);
}

// -- join --------------------------------------------------------------------------

#[tokio::test]
async fn join_code_with_spaces_and_newline_is_accepted() {
    let ray = fake_ray();
    let core = core_with(&ray, FakeHost::default());
    assert_eq!(step(&core.check("main").await.unwrap()), "network");
    ray.once(
        join_kind(),
        Reply::joined("home", "fd00:1::7".parse().unwrap()),
    );
    let code = invite_code(7, 8, 9);
    let (a, b) = code.split_at(30);
    let v = core.join("main", format!("  {a}\n{b} \r\n")).await.unwrap();
    assert_eq!(step(&v), "done", "{v:?}");
    assert_eq!(
        ray.request_kinds()
            .iter()
            .filter(|k| k.as_str() == "Join")
            .count(),
        1
    );
}

/// Wrong checksum, too long, oversized input: a local error, nothing sent
/// to Rayfish, and the code is not in the reply.
#[tokio::test]
async fn bad_codes_send_nothing_and_are_not_echoed() {
    let ray = fake_ray();
    let core = core_with(&ray, FakeHost::default());
    core.check("main").await.unwrap();
    ray.take_requests();
    let code = invite_code(7, 8, 9);
    let mut wrong: Vec<char> = code.chars().collect();
    let i = wrong.len() / 2;
    wrong[i] = if wrong[i] == '2' { '3' } else { '2' };
    let wrong: String = wrong.into_iter().collect();
    for raw in [
        wrong,
        format!("{code}{code}"),
        format!("{code}{}", " ".repeat(MAX_CODE_INPUT)),
        format!("{code}\u{0}"),
    ] {
        let v = core.join("main", raw.clone()).await.unwrap();
        let shown = format!("{v:?}");
        let msg = message(&v);
        assert!(msg.starts_with("invalid invite code"), "{msg}");
        assert!(v.message.as_ref().unwrap().error);
        assert!(!shown.contains(&code[..12]), "code echoed: {shown}");
        assert!(
            !shown.contains(&code[code.len() - 12..]),
            "code echoed: {shown}"
        );
        assert_eq!(step(&v), "network", "still on the join step");
        assert_eq!(v.busy, None, "button enabled again");
    }
    assert!(
        ray.take_requests().is_empty(),
        "fake Rayfish got nothing for a bad code"
    );
}

/// A join that never answers: "Joining…" while it runs, then the timeout
/// as an error line, and the step can be tried again.
#[tokio::test]
async fn join_timeout_spinner_then_error_then_enabled() {
    let ray = fake_ray();
    let core = Core::new(
        FakeHost::default(),
        admin(&ray).with_join_timeout(Duration::from_millis(400)),
    );
    core.opened(Entry::AddDevice);
    core.check("main").await.unwrap();
    ray.once(join_kind(), Reply::hang());
    let running = tokio::spawn({
        let core = core.clone();
        async move { core.join("main", invite_code(7, 8, 9)).await }
    });
    until(Duration::from_secs(5), || {
        core.view("main").unwrap().busy.is_some()
    })
    .await;
    let mid = core.view("main").unwrap();
    assert_eq!(mid.busy, Some("Joining… (this can take up to 30 seconds)"));
    // A second click meanwhile changes nothing and sends nothing.
    let again = core.join("main", invite_code(7, 8, 9)).await.unwrap();
    assert!(again.busy.is_some());

    let v = running.await.unwrap().unwrap();
    assert_eq!(v.busy, None, "enabled again");
    assert!(message(&v).contains("timed out"), "{v:?}");
    assert_eq!(step(&v), "network");
    assert_eq!(
        ray.request_kinds()
            .iter()
            .filter(|k| k.as_str() == "Join")
            .count(),
        1,
        "one Join for two clicks"
    );
}

#[tokio::test]
async fn queued_join_installs_the_engine_and_says_waiting() {
    let ray = fake_ray();
    let core = core_with(&ray, FakeHost::default());
    core.check("main").await.unwrap();
    // rf:src/daemon/mesh/create_join.rs:444
    ray.once(
        join_kind(),
        Reply::ok(
            "join request sent - waiting for coordinator approval (run `ray status` to check)",
        ),
    );
    let v = core.join("main", invite_code(7, 8, 9)).await.unwrap();
    match &v.screen {
        Screen::Done { text } => {
            assert!(
                text.starts_with("Waiting for a coordinator to admit this Mac"),
                "{text}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(core.inner.host.engine_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn already_on_that_network_passes_rayfish_error_through() {
    let ray = fake_ray();
    let core = core_with(&ray, FakeHost::default());
    core.check("main").await.unwrap();
    // rf:src/daemon/mesh/create_join.rs:596-599
    ray.once(
        join_kind(),
        Reply::error("already in this network as 'home'\u{1b}[2J"),
    );
    let v = core.join("main", invite_code(7, 8, 9)).await.unwrap();
    assert_eq!(
        message(&v),
        "Rayfish: already in this network as 'home'?[2J"
    );
    assert_eq!(step(&v), "network");
    assert_eq!(core.inner.host.engine_calls.load(Ordering::SeqCst), 0);
}

/// The window closes while Rayfish is still answering: the join runs to
/// the end in its own task; its result does not bring the closed window's
/// flow back, nor land in a window opened again meanwhile.
#[tokio::test]
async fn window_closed_mid_join_still_completes() {
    let ray = fake_ray();
    let core = core_with(&ray, FakeHost::default());
    core.opened(Entry::AddDevice);
    core.check("main").await.unwrap();
    ray.once(
        join_kind(),
        Reply::joined("home", "fd00:1::7".parse().unwrap()).delay(Duration::from_millis(400)),
    );
    let call = tokio::spawn({
        let core = core.clone();
        async move { core.join("main", invite_code(7, 8, 9)).await }
    });
    until(Duration::from_secs(5), || {
        ray.request_kinds().contains(&"Join".to_owned())
    })
    .await;
    // The window goes away: its command future is dropped, its flow removed.
    call.abort();
    core.closed(Entry::AddDevice);
    core.opened(Entry::AddDevice);

    until(Duration::from_secs(5), || {
        core.inner.finished.load(Ordering::SeqCst) == 1
    })
    .await;
    let reopened = core.view("main").unwrap();
    assert_eq!(step(&reopened), "checking", "new window, fresh flow");
    assert_eq!(reopened.busy, None);
    assert_eq!(
        core.inner.host.engine_calls.load(Ordering::SeqCst),
        0,
        "no engine step for a closed window"
    );
}

/// The Add a device page's flow exists only while the page is shown: every
/// call from `main` before it is shown is refused and sends nothing; a join
/// still running when the page is left completes, and its reply neither
/// shows nor brings the flow back (M-R4).
#[tokio::test]
async fn add_page_flow_only_while_the_page_is_shown() {
    let ray = fake_ray();
    let core = Core::new(FakeHost::default(), admin(&ray));
    let code = invite_code(7, 8, 9);
    assert_eq!(core.view("main").unwrap_err(), PAGE_CLOSED);
    assert_eq!(core.check("main").await.unwrap_err(), PAGE_CLOSED);
    assert_eq!(core.rayfish("main").await.unwrap_err(), PAGE_CLOSED);
    let e = core.create("main", "home".into()).await.unwrap_err();
    assert_eq!(e, PAGE_CLOSED);
    assert_eq!(
        core.join("main", code.clone()).await.unwrap_err(),
        PAGE_CLOSED
    );
    assert_eq!(core.engine("main").await.unwrap_err(), PAGE_CLOSED);
    assert_eq!(core.open_rayfish("main").await.unwrap_err(), PAGE_CLOSED);
    assert!(ray.request_kinds().is_empty(), "{:?}", ray.request_kinds());
    assert_eq!(core.inner.host.detections.load(Ordering::SeqCst), 0);
    assert!(core.inner.host.prompts.lock().unwrap().is_empty());
    // The Setup window's flow is not affected.
    assert!(core.view("setup").is_ok());

    // Shown: the flow runs; left mid-join: the join completes, its reply is
    // refused and no flow comes back.
    core.opened(Entry::AddDevice);
    assert_eq!(step(&core.check("main").await.unwrap()), "network");
    ray.once(
        join_kind(),
        Reply::joined("home", "fd00:1::7".parse().unwrap()).delay(Duration::from_millis(400)),
    );
    let call = tokio::spawn({
        let core = core.clone();
        async move { core.join("main", code).await }
    });
    until(Duration::from_secs(5), || {
        ray.request_kinds().contains(&"Join".to_owned())
    })
    .await;
    core.closed(Entry::AddDevice);
    assert_eq!(call.await.unwrap().unwrap_err(), PAGE_CLOSED);
    assert_eq!(core.inner.finished.load(Ordering::SeqCst), 1);
    assert_eq!(core.view("main").unwrap_err(), PAGE_CLOSED, "no flow made");
    assert_eq!(core.inner.host.engine_calls.load(Ordering::SeqCst), 0);
}

/// `setup_close` closes the Setup window only (M-R4: never the main
/// window, whose Add a device page uses the other setup commands).
#[test]
fn setup_close_refuses_the_main_window() {
    assert_eq!(close_allowed("setup"), Ok(()));
    for label in ["main", "invite", "approvals", "join", "", "Setup"] {
        assert_eq!(close_allowed(label).unwrap_err(), REFUSED, "{label:?}");
    }
}

/// Not operator → the Grant step; its prompt runs only on the click, with
/// mode `grant`; afterwards the join step is back.
#[tokio::test]
async fn not_operator_leads_to_grant_access() {
    let ray = fake_ray();
    ray.set_auth(Auth::NotOperator);
    let core = core_with(&ray, FakeHost::default());
    core.check("main").await.unwrap();
    let v = core.join("main", invite_code(7, 8, 9)).await.unwrap();
    assert_eq!(step(&v), "grant", "{v:?}");
    assert!(!v.message.as_ref().unwrap().error, "not a generic error");
    assert!(
        core.inner.host.prompts.lock().unwrap().is_empty(),
        "no prompt by itself"
    );

    // Rechecking keeps the refusal: still the Grant step.
    assert_eq!(step(&core.check("main").await.unwrap()), "grant");

    ray.set_auth(Auth::Operator);
    let v = core.rayfish("main").await.unwrap();
    assert_eq!(*core.inner.host.prompts.lock().unwrap(), [Mode::Grant]);
    assert_eq!(step(&v), "network");
    assert_eq!(message(&v), "Your account may now change Rayfish settings.");
}

// -- create ------------------------------------------------------------------------

#[tokio::test]
async fn create_errors_are_one_line_and_success_moves_on() {
    let ray = FakeRay::start();
    let mut status = FakeStatus::new(1).network(network("home", RayRole::Coordinator, vec![]));
    status.daemon_version = nest_ui::install::RAYFISH_VERSION.into();
    ray.on(Kind::status(), Reply::status(status));
    let core = core_with(&ray, FakeHost::default());
    // On a network already: Setup skips the network step...
    assert_eq!(step(&core.check("setup").await.unwrap()), "done");
    // ...Join does not.
    assert_eq!(step(&core.check("main").await.unwrap()), "network");
    ray.take_requests();

    let cases = [
        ("home", "Rayfish: network 'home' already active"),
        ("Home", "invalid network name \"Home\""),
        ("any", "the network name \"any\" is reserved"),
        ("", "give a network name"),
        ("ho\nme", "The network name contains control characters."),
    ];
    for (name, want) in cases {
        let v = core.create("main", name.into()).await.unwrap();
        let msg = message(&v);
        assert!(msg.starts_with(want), "{name:?}: {msg}");
        assert!(!msg.contains('\n'));
        assert_eq!(step(&v), "network");
    }
    let long = core
        .create("main", "a".repeat(MAX_NAME_INPUT + 1))
        .await
        .unwrap();
    assert_eq!(message(&long), "The network name is too long.");
    // Only "home" reached Rayfish; every other case was refused locally.
    assert_eq!(ray.request_kinds(), ["Create"]);

    let v = core.create("main", "lab".into()).await.unwrap();
    assert_eq!(step(&v), "done", "{v:?}");
    assert_eq!(ray.created_networks(), ["lab"]);
}

// -- engine step -----------------------------------------------------------------

#[tokio::test]
async fn engine_failure_is_shown_and_retry_works() {
    let ray = fake_ray();
    let host = FakeHost::default();
    host.engine_results
        .lock()
        .unwrap()
        .push_back(Err("launchctl bootstrap failed (exit 5)".into()));
    let core = core_with(&ray, host);
    core.check("setup").await.unwrap();
    let v = core.create("setup", "home".into()).await.unwrap();
    assert_eq!(step(&v), "engine:failed");
    assert!(message(&v).contains("launchctl bootstrap failed"), "{v:?}");

    let v = core.engine("setup").await.unwrap();
    assert_eq!(step(&v), "done");
    assert_eq!(core.inner.host.engine_calls.load(Ordering::SeqCst), 2);
    // Nothing left to retry.
    core.engine("setup").await.unwrap();
    assert_eq!(core.inner.host.engine_calls.load(Ordering::SeqCst), 2);
}

// -- the admin prompt ----------------------------------------------------------------

fn not_installed() -> FakeHost {
    let host = FakeHost::default();
    *host.probe.lock().unwrap() = Some(RayProbe::NotRunning);
    host
}

#[tokio::test]
async fn install_prompt_runs_on_click_then_moves_on() {
    let ray = fake_ray();
    let core = core_with(&ray, not_installed());
    assert_eq!(step(&core.check("setup").await.unwrap()), "install");
    assert!(
        core.inner.host.prompts.lock().unwrap().is_empty(),
        "detecting never prompts"
    );

    // Rayfish runs after the install.
    *core.inner.host.probe.lock().unwrap() = None;
    let v = core.rayfish("setup").await.unwrap();
    assert_eq!(*core.inner.host.prompts.lock().unwrap(), [Mode::Install]);
    assert_eq!(step(&v), "network");
    assert_eq!(message(&v), "Rayfish is installed.");
    // No Rayfish step now: a stray call prompts nothing.
    core.rayfish("setup").await.unwrap();
    assert_eq!(core.inner.host.prompts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cancelled_prompt_changes_nothing_and_can_be_retried() {
    let ray = fake_ray();
    let host = not_installed();
    host.prompt_results
        .lock()
        .unwrap()
        .push_back(Err(InstallError::Cancelled));
    let core = core_with(&ray, host);
    core.check("setup").await.unwrap();
    let v = core.rayfish("setup").await.unwrap();
    assert_eq!(message(&v), "Nothing was changed.");
    assert_eq!(step(&v), "install");
    core.rayfish("setup").await.unwrap();
    assert_eq!(core.inner.host.prompts.lock().unwrap().len(), 2);
}

/// Timeout: "may still be running — check again"; the button is gone and a
/// click does not prompt again; "Check again" detects instead.
#[tokio::test]
async fn timeout_offers_check_again_which_detects_not_prompts() {
    let ray = fake_ray();
    let host = not_installed();
    host.prompt_results
        .lock()
        .unwrap()
        .push_back(Err(InstallError::Timeout {
            after: Duration::from_secs(360),
        }));
    let core = core_with(&ray, host);
    core.check("setup").await.unwrap();
    let detections = core.inner.host.detections.load(Ordering::SeqCst);
    let v = core.rayfish("setup").await.unwrap();
    assert_eq!(step(&v), "install:check-only");
    assert!(message(&v).contains("may still be running"), "{v:?}");
    assert_eq!(
        core.inner.host.detections.load(Ordering::SeqCst),
        detections,
        "no detection right after a timeout"
    );
    core.rayfish("setup").await.unwrap();
    assert_eq!(
        core.inner.host.prompts.lock().unwrap().len(),
        1,
        "no second prompt"
    );

    // Check again: the script finished meanwhile.
    *core.inner.host.probe.lock().unwrap() = None;
    let v = core.check("setup").await.unwrap();
    assert_eq!(step(&v), "network");
    assert_eq!(core.inner.host.prompts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn double_click_on_the_prompt_button_prompts_once() {
    let ray = fake_ray();
    let host = FakeHost {
        prompt_delay: Duration::from_millis(300),
        ..not_installed()
    };
    let core = core_with(&ray, host);
    core.check("setup").await.unwrap();
    let (a, b) = tokio::join!(core.rayfish("setup"), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        core.rayfish("setup").await
    });
    assert!(
        b.unwrap().busy.is_some(),
        "second click saw the step running"
    );
    a.unwrap();
    assert_eq!(core.inner.host.prompts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn app_mode_offers_open_rayfish_and_never_prompts() {
    let ray = fake_ray();
    let core = core_with(
        &ray,
        FakeHost {
            app_installed: true,
            ..FakeHost::default()
        },
    );
    assert_eq!(step(&core.check("setup").await.unwrap()), "app");
    core.rayfish("setup").await.unwrap();
    assert!(core.inner.host.prompts.lock().unwrap().is_empty());
    let v = core.open_rayfish("setup").await.unwrap();
    assert_eq!(core.inner.host.app_opens.load(Ordering::SeqCst), 1);
    assert_eq!(v.busy, None);
}

/// The Setup window and the Add a device page have their own flows.
#[tokio::test]
async fn windows_have_separate_flows() {
    let ray = fake_ray();
    let core = core_with(&ray, FakeHost::default());
    core.check("setup").await.unwrap();
    assert_eq!(step(&core.view("setup").unwrap()), "network");
    assert_eq!(step(&core.view("main").unwrap()), "checking");
    core.closed(Entry::Setup);
    assert_eq!(step(&core.view("setup").unwrap()), "checking");
}
