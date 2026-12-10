//! The OS answer's firewall rule (orchestrator decision M-R6).
//!
//! Rayfish's firewall denies inbound TCP unless a rule allows it
//! (rf:src/firewall.rs:16-27), so the OS answer ([`super::PORT`]) is reached
//! only where a rule lets the asker in. The engine keeps one narrow rule per
//! network this machine is on, exactly what
//! [`RayAdmin::allow_device_os_port`] sends:
//!
//! `FirewallAdd { in, allow, tcp, port 47318, peer: any, network: <name> }`,
//! shown by `FirewallShow` as `in allow tcp 47318 any <name>`, added locally
//! ([`is_rule_shape`]).
//!
//! One rule per network rather than one on every network
//! (`network: None`): a deny rule the user made for one network
//! ([`denied`]) then keeps only that network without the rule, and the rule
//! has the same per-network shape `nestwork open` and `share` use. Rayfish's
//! `FirewallAdd` takes one network or none (ray-proto/src/ipc.rs `FirewallAdd`),
//! so no narrower single form exists.
//!
//! [`RuleKeeper`] decides, from a Rayfish reading and a `FirewallShow`, which
//! networks get the rule now:
//! - only while Rayfish is up (an [`Overview`] with `active`); on standby or
//!   without a reading, nothing is read or sent;
//! - a network whose rule is there ([`present`]: this rule, or the same
//!   selector allowed by the network's own suggestion) gets nothing;
//! - a network where an inbound deny rule may stop TCP [`super::PORT`]
//!   ([`denied`]) gets nothing: `FirewallAdd` puts a new rule first
//!   (rf:src/daemon/mesh/firewall.rs:89-100), so the rule would override the
//!   user's deny. Logged once per engine run;
//! - a network named `any` (or a name Rayfish would refuse) gets nothing:
//!   `FirewallShow` cannot tell a rule for it from a rule for every network
//!   (rf:src/firewall.rs:1214);
//! - a missing rule is added once. If it goes missing again after that (the
//!   user removed it), it is added once more; the next time it goes missing
//!   it is left alone until the engine restarts (logged once per run);
//! - Rayfish refusing the change (not the operator, or a socket that is not
//!   root's): no change is sent for [`REFUSED_PAUSE`]; logged once per run.
//!   Another failure: that network waits [`ERROR_PAUSE`].
//!
//! The engine checks every [`CHECK_INTERVAL`] ([`check`]), first at start,
//! so a network joined while it runs gets the rule within a minute. Rayfish
//! keeps a network's rules when the machine leaves it
//! (rf:src/daemon/network_registry.rs:958-970, 1048-1062): the rule stays,
//! and lets nobody in until this machine is on that network again.
//!
//! Log lines ([`log_line`], on the engine's stderr) carry counts only,
//! never a network name.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::error::NestError;
use crate::ray::mutate::{
    FirewallList, FirewallRule, RESERVED_NETWORK_NAME, RayAdmin, check_ray_label,
};
use crate::ray::{Machine, Overview};
use crate::services::{may_deny_inbound_tcp, networks_in_reach};

use super::PORT;

/// How often the engine checks the rule (and at most that often).
pub const CHECK_INTERVAL: Duration = Duration::from_secs(60);

/// After Rayfish refused a change (operator rights), no change is sent for
/// this long.
pub const REFUSED_PAUSE: Duration = Duration::from_secs(30 * 60);

/// After another failed add, that network waits this long.
pub const ERROR_PAUSE: Duration = Duration::from_secs(5 * 60);

/// Times a network's rule is re-added after it went missing in one engine
/// run.
pub const MAX_READDS: u32 = 1;

/// `rule` is the OS answer's rule, exactly as
/// [`RayAdmin::allow_device_os_port`] sends it, for whichever network it
/// names: inbound, allow, TCP, port [`PORT`] alone, any peer, scoped to one
/// named network (never `any`), added locally. It lets in TCP [`PORT`] only
/// (Nestwork's system answer); `close` names it apart from what still lets
/// machines in.
pub fn is_rule_shape(rule: &FirewallRule) -> bool {
    rule.network != RESERVED_NETWORK_NAME
        && rule.suggested_by.is_none()
        && rule.direction == "in"
        && rule.action == "allow"
        && rule.protocol == "tcp"
        && rule.port == PORT.to_string()
        && rule.peer == "any"
}

/// The rule's selector (Rayfish's `same_selector`: everything but action and
/// origin, rf:src/firewall.rs:206-212) for `network`.
fn same_selector(rule: &FirewallRule, network: &str) -> bool {
    rule.direction == "in"
        && rule.protocol == "tcp"
        && rule.port == PORT.to_string()
        && rule.peer == "any"
        && rule.network == network
}

/// An allow rule with the rule's own selector for `network` (inbound, TCP,
/// port [`PORT`] alone, any peer, scoped to `network`), of any origin: this
/// rule ([`is_rule_shape`]), or the same rule added by hand or suggested by a
/// network. `FirewallAdd` would replace it
/// (rf:src/daemon/mesh/firewall.rs:97-98), so none is added.
pub fn present(list: &FirewallList, network: &str) -> bool {
    list.rules
        .iter()
        .any(|r| same_selector(r, network) && r.action == "allow")
}

/// An inbound deny rule that may stop TCP [`PORT`] for some machine on
/// `network` ([`may_deny_inbound_tcp`]: TCP or every protocol, any peer, a
/// port text that covers it or that Nestwork cannot read; local or
/// suggested): scoped to `network`, to every network (`any`), or to another
/// network a machine on `network` also shares with this one
/// ([`networks_in_reach`] over `machines`; Rayfish matches a rule's network
/// against every network the peer shares, rf:src/firewall.rs:577-583). The
/// rule would go first and override it for those machines, so none is
/// added.
pub fn denied(list: &FirewallList, network: &str, machines: &[Machine]) -> bool {
    let reach = networks_in_reach(machines, network, None);
    list.rules.iter().any(|r| {
        may_deny_inbound_tcp(r, PORT)
            && (r.network == RESERVED_NETWORK_NAME || reach.contains(&r.network))
    })
}

/// The networks that should have the rule: every joined network while
/// Rayfish is up, but not `any` nor a name Rayfish would refuse. Empty on
/// standby.
pub fn wanted(overview: &Overview) -> Vec<String> {
    if !overview.active {
        return Vec::new();
    }
    overview
        .networks
        .iter()
        .map(|n| n.name.clone())
        .filter(|n| n != RESERVED_NETWORK_NAME && check_ray_label("network name", n).is_ok())
        .collect()
}

#[derive(Debug, Clone, Default)]
struct NetRule {
    /// The rule was seen, or added, in this run.
    seen: bool,
    /// Re-adds after it went missing.
    readds: u32,
    /// It went missing more than [`MAX_READDS`] times: left alone.
    gave_up: bool,
    /// No add before this (after a failed add).
    wait_until: Option<Instant>,
}

/// What the engine remembers about the rule in one run. Pure: [`check`]
/// feeds it readings and results.
#[derive(Debug, Clone, Default)]
pub struct RuleKeeper {
    nets: BTreeMap<String, NetRule>,
    /// No change before this (Rayfish refused one).
    refused_until: Option<Instant>,
    logged_refused: bool,
    logged_gave_up: bool,
    logged_denied: bool,
    logged_error: bool,
}

impl RuleKeeper {
    /// The networks among `wanted` ([`wanted`]) to add the rule to now,
    /// given `list` (this machine's firewall) and `machines` (the reading's
    /// roster, for [`denied`]). Each returned network must
    /// be ended with [`RuleKeeper::added`] or [`RuleKeeper::failed`].
    /// Networks no longer wanted are forgotten (joined again later, they
    /// start over).
    pub fn plan(
        &mut self,
        wanted: &[String],
        machines: &[Machine],
        list: &FirewallList,
        now: Instant,
    ) -> Vec<String> {
        self.nets.retain(|n, _| wanted.contains(n));
        let refused = self.refused(now);
        let mut out = Vec::new();
        let mut denied_any = false;
        let mut gave_up_now = false;
        for n in wanted {
            let state = self.nets.entry(n.clone()).or_default();
            if present(list, n) {
                state.seen = true;
                continue;
            }
            if state.gave_up {
                continue;
            }
            if denied(list, n, machines) {
                denied_any = true;
                continue;
            }
            if state.seen && state.readds >= MAX_READDS {
                state.gave_up = true;
                gave_up_now = true;
                continue;
            }
            if refused || state.wait_until.is_some_and(|t| now < t) {
                continue;
            }
            out.push(n.clone());
        }
        if denied_any && !self.logged_denied {
            self.logged_denied = true;
            log_line(&format!(
                "a deny rule may stop TCP port {PORT} for machines on a network, so no allow \
                 rule is added there (not logged again until the engine restarts)"
            ));
        }
        if gave_up_now && !self.logged_gave_up {
            self.logged_gave_up = true;
            log_line(&format!(
                "the firewall rule for TCP port {PORT} was removed again on a network; it is \
                 left out there until the engine restarts"
            ));
        }
        out
    }

    /// Rayfish refused a change less than [`REFUSED_PAUSE`] before `now`.
    pub fn refused(&self, now: Instant) -> bool {
        self.refused_until.is_some_and(|t| now < t)
    }

    /// The rule was added to `network`.
    pub fn added(&mut self, network: &str) {
        let state = self.nets.entry(network.to_owned()).or_default();
        if state.seen {
            state.readds += 1;
        }
        state.seen = true;
        state.wait_until = None;
    }

    /// Adding the rule to `network` failed with `error`.
    pub fn failed(&mut self, network: &str, error: &NestError, now: Instant) {
        if let Some(why) = refusal(error) {
            self.refused_until = Some(now + REFUSED_PAUSE);
            if !self.logged_refused {
                self.logged_refused = true;
                log_line(&format!(
                    "the firewall rule for TCP port {PORT} was not added: {why}. Tried again \
                     every {} minutes; not logged again until the engine restarts",
                    minutes(REFUSED_PAUSE)
                ));
            } else {
                tracing::debug!("device OS: firewall rule refused again");
            }
            return;
        }
        self.nets.entry(network.to_owned()).or_default().wait_until = Some(now + ERROR_PAUSE);
        if !self.logged_error {
            self.logged_error = true;
            log_line(&format!(
                "adding the firewall rule for TCP port {PORT} failed ({}); tried again in {} \
                 minutes (not logged again until the engine restarts)",
                error_kind(error),
                minutes(ERROR_PAUSE)
            ));
        } else {
            tracing::debug!(
                kind = error_kind(error),
                "device OS: adding the firewall rule failed"
            );
        }
    }
}

/// One line on the engine's stderr, which is its log (the LaunchAgent's
/// `engine.log`, the Windows app's `engine.log`, `nestwork daemon`'s
/// terminal): Nestwork installs no `tracing` subscriber, so `tracing` events
/// reach no log. Callers log each kind once per run (the add line at most
/// twice per network). Never a network name.
fn log_line(text: &str) {
    tracing::info!("device OS: {text}");
    eprintln!("nestwork engine: device OS: {text}");
}

/// Why no change can be sent for a while, for the errors that stop every
/// change, not one network's: Rayfish refused it (its permission text has
/// Nestwork's fix for this daemon mode: operator rights, or the macOS
/// Rayfish app's user), or the daemon socket failed Nestwork's owner check
/// (nothing was sent). `None` for any other error.
fn refusal(e: &NestError) -> Option<String> {
    match e {
        NestError::RayPermission { hint } => {
            Some(format!("Rayfish refused it (permission denied). {hint}"))
        }
        NestError::RaySocketUntrusted { reason, .. } => Some(format!(
            "the Rayfish socket failed Nestwork's owner check ({reason}), so nothing was sent"
        )),
        _ => None,
    }
}

/// Whole minutes of `d`, for log lines.
fn minutes(d: Duration) -> u64 {
    d.as_secs() / 60
}

/// A short name of the error's kind for logs (no text from Rayfish).
fn error_kind(e: &NestError) -> &'static str {
    match e {
        NestError::RayUnavailable { .. } => "rayfish unavailable",
        NestError::Timeout { .. } => "timeout",
        NestError::Ray { .. } => "rayfish error",
        NestError::UnknownNetwork { .. } => "not on the network",
        _ => "other",
    }
}

/// One check: with Rayfish up (`overview` active), read the firewall and add
/// the rule where [`RuleKeeper::plan`] says, one `FirewallAdd` per network.
/// Returns the networks it added the rule to. Nothing is read or sent on
/// standby, without a reading, or on no network.
pub async fn check(
    keeper: &mut RuleKeeper,
    admin: &RayAdmin,
    overview: Option<&Overview>,
    now: Instant,
) -> Vec<String> {
    let Some(overview) = overview else {
        return Vec::new();
    };
    let wanted = wanted(overview);
    if wanted.is_empty() {
        return Vec::new();
    }
    let list = match admin.firewall_list(None).await {
        Ok(l) => l,
        Err(e) => {
            tracing::debug!(kind = error_kind(&e), "device OS: cannot read the firewall");
            return Vec::new();
        }
    };
    let mut done = Vec::new();
    for network in keeper.plan(&wanted, &overview.machines, &list, now) {
        match admin.allow_device_os_port(&network).await {
            Ok(_) => {
                keeper.added(&network);
                done.push(network);
            }
            Err(e) => {
                keeper.failed(&network, &e, now);
                // Refused: the other networks would be refused too.
                if keeper.refused(now) {
                    break;
                }
            }
        }
    }
    if !done.is_empty() {
        log_line(&format!(
            "firewall rule for TCP port {PORT} added on {} network(s), so your other devices \
             can see this one's system",
            done.len()
        ));
    }
    done
}

/// How the engine keeps the rule ([`run`]).
#[derive(Debug, Clone)]
pub struct RuleConfig {
    /// Sends the changes (operator rights; the socket must be root's on
    /// Unix outside tests).
    pub admin: RayAdmin,
    /// [`CHECK_INTERVAL`] outside tests.
    pub interval: Duration,
}

impl RuleConfig {
    pub fn new(admin: RayAdmin) -> Self {
        Self {
            admin,
            interval: CHECK_INTERVAL,
        }
    }
}

/// Keep the rule until `cancel` fires: [`check`] at once, then every
/// `config.interval`, with the reading `reading` gives (the engine's own
/// Rayfish `Status`, refreshed when old).
pub async fn run<F, Fut>(reading: F, config: RuleConfig, cancel: CancellationToken)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Option<Arc<Overview>>>,
{
    let mut keeper = RuleKeeper::default();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = async {
                let overview = reading().await;
                check(&mut keeper, &config.admin, overview.as_deref(), Instant::now()).await;
            } => {}
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(config.interval) => {}
        }
    }
}

#[cfg(test)]
mod tests;
