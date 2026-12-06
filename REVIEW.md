# Review guide

## Review settings
- Security pass on High: on — High paths touch auth, keys, terminal access and a local socket boundary.
- Nit cap: 5 — keep reviews on substance; style is enforced by fmt and clippy `-D warnings`.
- Incident log: off.

## High paths
A change to any of these is reviewed as High, whatever the slice tier.

| Path | Why |
|---|---|
| `crates/nest-core/src/ray/mutate.rs` | sends invites, SSH grants and firewall changes with operator rights |
| `crates/nest-core/src/ssh/**` | host-key trust and SSH auth |
| `crates/nest-core/src/term.rs` | remote shell = full control of a machine |
| `crates/nest-core/src/forward.rs` | opens local listeners into remote services |
| `crates/nest-core/src/identity.rs` | private key storage |
| `crates/nest-core/src/approvals.rs` | who may use clipboard and services |
| `crates/nest-core/src/link/**` | engine-to-engine auth; parses hostile input |
| `crates/nest-core/src/control/**` | local control boundary |
| `crates/nest-core/src/clip/concealed.rs` | the only unsafe code; password-manager skip |
| `crates/nest-core/src/clip/sync.rs` | moves possibly-secret text between machines |
| `crates/nest-cli/src/cmd/shell.rs` | raw terminal mode and escape handling |
| `Cargo.toml` | dependency pins (supply chain: `ray-proto` git tag) |

## What broken means here
- A peer, local user or program gets access it was not granted: a shell, files, clipboard text, a port, or engine control without approval or the right uid.
- A secret leaves where it belongs: invite codes, keys, clipboard text or file contents in logs, errors, other users' reach, or files not 0600.
- Trust is skipped: a changed host key or unknown engine key is accepted, or a symlinked path is followed into a secret file.
- Hostile input (daemon reply, link frame, SFTP name) causes a panic, a hang without timeout, or unbounded memory.
- The terminal is left in raw mode, or a command reports success when it failed.
