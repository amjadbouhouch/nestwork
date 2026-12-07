//! `nestwork ssh-access status|grant|remove`. Slice S2.
//!
//! Grants are Rayfish's per-network mesh SSH allow lists
//! (`FirewallSshAllow`); the machine always goes to Rayfish as its full
//! endpoint id.

use std::fmt::Write as _;
use std::process::ExitCode;

use nest_core::ray::Overview;
use nest_core::ray::model::{clean_name, find_machine};
use nest_core::ray::mutate::{RayAdmin, SshAccess, SshGrant};

/// Who may log in to this machine over mesh SSH
///
/// `status` is open to any user; `grant` and `remove` need operator rights on
/// the Rayfish daemon (`sudo ray set-operator $USER` once per machine).
#[derive(Debug, clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Show whether mesh SSH is on and who may log in
    Status,
    /// Let a machine log in to this one over mesh SSH
    Grant {
        /// Network the grant applies to (as `nestwork status` names it)
        network: String,
        /// Machine: hostname, short id, endpoint id or mesh IPv6 (see `nestwork peers`)
        machine: String,
        /// Local account it may log in as; repeat or comma-separate. Default:
        /// any non-root account. `*` = any account, including root
        #[arg(long = "user", short = 'u', value_delimiter = ',', value_name = "USER")]
        users: Vec<String>,
    },
    /// Remove a machine's mesh SSH grant
    Remove {
        /// Network (as `nestwork status` names it)
        network: String,
        /// Machine: hostname, short id, endpoint id or mesh IPv6; or the full
        /// 64-character id of a stored grant, as `ssh-access status` shows it
        /// for machines that left
        machine: String,
    },
}

/// Rayfish stores a grant under the Rayfish user identity of the device
/// (rf:src/daemon/mesh/firewall.rs:784-791), not the device itself.
pub const PER_USER_NOTE: &str = "Rayfish keeps this grant per Rayfish user: every device of \
     the same user may log in too, including devices paired later.";

/// Shown when the embedded SSH server is off.
pub const SSH_OFF_HINT: &str = "Mesh SSH is off on this machine, so grants have no effect. \
     Turn it on with `ray ssh on`.";

pub async fn run(args: Args) -> anyhow::Result<ExitCode> {
    let admin = RayAdmin::from_env();
    match args.action {
        Action::Status => {
            let access = admin.ssh_status().await?;
            let overview = admin.client().overview().await?;
            print!("{}", render_status(&access, &overview));
        }
        Action::Grant {
            network,
            machine,
            users,
        } => {
            admin.ssh_grant(&network, &machine, users.clone()).await?;
            let label = label_for(&admin, &machine).await;
            println!(
                "{label} may now log in over mesh SSH on {:?} as {}.",
                clean_name(&network),
                users_text(&users)
            );
            if users.iter().any(|u| u == "*") {
                println!("That includes root.");
            }
            println!("{PER_USER_NOTE}");
            print_off_hint(&admin).await;
        }
        Action::Remove { network, machine } => {
            admin.ssh_remove(&network, &machine).await?;
            let label = label_for(&admin, &machine).await;
            println!(
                "Removed the mesh SSH grant of {label} on {:?}.",
                clean_name(&network)
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn label_for(admin: &RayAdmin, machine: &str) -> String {
    match admin.client().overview().await {
        Ok(o) => match o.find(machine) {
            Ok(m) => m.label(),
            Err(_) => format!("{:?}", clean_name(machine)),
        },
        Err(_) => format!("{:?}", clean_name(machine)),
    }
}

async fn print_off_hint(admin: &RayAdmin) {
    if let Ok(access) = admin.ssh_status().await
        && !access.enabled
    {
        println!("{SSH_OFF_HINT}");
    }
}

pub fn users_text(users: &[String]) -> String {
    if users.is_empty() {
        "any non-root user".into()
    } else if users.iter().any(|u| u == "*") {
        "any user, including root".into()
    } else {
        users
            .iter()
            .map(|u| clean_name(u))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Name a grant's peer: `*`, a known machine's label, or the short id.
fn peer_text(g: &SshGrant, overview: &Overview) -> String {
    if g.peer == "*" {
        return "any machine on the network".into();
    }
    if let Ok(m) = find_machine(&overview.machines, &g.peer)
        && m.endpoint_id == g.peer.to_ascii_lowercase()
    {
        return m.label();
    }
    // Grants are stored per Rayfish user identity: name every device of it.
    let devices: Vec<String> = overview
        .machines
        .iter()
        .filter(|m| m.holds_identity(&g.peer))
        .map(|m| m.label())
        .collect();
    if !devices.is_empty() {
        return format!("Rayfish user of {}", devices.join(", "));
    }
    if g.peer.len() == 64 && g.peer.bytes().all(|b| b.is_ascii_hexdigit()) {
        // Full id: `ssh-access remove` takes it as the stored grant literal.
        return format!("{} (not on your networks now)", g.peer.to_ascii_lowercase());
    }
    format!("{:?}", clean_name(&g.peer))
}

pub fn render_status(a: &SshAccess, overview: &Overview) -> String {
    let mut out = String::new();
    if a.enabled {
        let _ = writeln!(out, "Mesh SSH: on, port {}", a.port);
    } else {
        let _ = writeln!(out, "Mesh SSH: off (port {} when on)", a.port);
        let _ = writeln!(out, "{SSH_OFF_HINT}");
    }
    if a.networks.is_empty() {
        let _ = writeln!(out, "\nNo machine may log in over mesh SSH.");
        let _ = writeln!(
            out,
            "Grant one with `nestwork ssh-access grant <network> <machine>`."
        );
        return out;
    }
    for net in &a.networks {
        let title = if net.network == "*" {
            "every shared network".to_owned()
        } else {
            format!("{:?}", clean_name(&net.network))
        };
        let _ = writeln!(out, "\nOn {title}:");
        let rows: Vec<(String, String)> = net
            .grants
            .iter()
            .map(|g| (peer_text(g, overview), users_text(&g.users)))
            .collect();
        let w = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
        for (who, users) in rows {
            let _ = writeln!(out, "  {who:<w$}  as {users}");
        }
    }
    out
}
