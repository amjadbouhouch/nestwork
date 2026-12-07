# Nestwork manual tests

Hand checks on real machines. They prove what the automated tests cannot (plan §7):
the real Rayfish daemon, real mesh SSH, the real `sftp-server`, real clipboards,
real terminals and real networks. The automated end-to-end test
(`crates/nest-cli/tests/e2e.rs`) covers the same flow against fakes.

Run them after [§9 step 0](rayfish-test-guide.md) showed Rayfish v0.5.21 works on
your machines. Tick each box. Write down anything that differs in section 19.

## 0. Setup

Machines:

| Name in this file | What | Rayfish |
|---|---|---|
| `mac` | macOS, your user | v0.5.21: once as the signed app (app mode), once as the CLI daemon (`ray up`) |
| `linux` | Linux desktop (X11 session, then Wayland session) | v0.5.21 CLI daemon |
| `mac2` (optional) | a second Mac, or a third machine of any kind | v0.5.21, for section 5 |

Both machines:

1. Build: `cargo build --release` in this repo. Put `target/release/nestwork` on your `PATH`.
2. Check: `ray --version` prints 0.5.21; `nestwork --version` prints a version.
3. Use the same user name on both machines, unless section 6.3 says otherwise.
4. Network name in this file: `home`. Machine names: the hostnames `ray status` shows (`mac`, `linux`).

Rules:

- `nestwork` never needs `sudo`. These steps do: `ray set-operator`, `ray stop`, `ray start`,
  the host-key swap in 7.2 and the `ip6tables` rule in 15.5.
- Exit status: run `echo $?` right after a command.
- Each check: **Do** = commands, **Expect** = what you must see.

## 1. First run touches nothing

- [ ] **1.1 Help needs no home.**
  Do: `mv ~/.nestwork ~/.nestwork.bak 2>/dev/null; nestwork --help; nestwork status --help; ls -d ~/.nestwork`
  Expect: help texts print; `ls` says no such file. Restore your backup if you moved one.
- [ ] **1.2 No Rayfish.**
  Do (Linux): `sudo ray stop`, then `nestwork status; echo $?`. Then `sudo ray start`.
  Expect: `Rayfish is not running (no daemon at /var/run/rayfish/rayfish.sock)`, exit 3.

## 2. Status, peers, ping on every Rayfish mode

Setup: `mac` and `linux` on network `home` (from step 0). Do each check three
times: `mac` in app mode, `mac` with the CLI daemon, and `linux`.

- [ ] **2.1 status.**
  Do: `nestwork status`
  Expect: `This machine: <name> (<short id>)`, `Rayfish: active, daemon 0.5.21`, a row for `home`
  with your role (`coordinator` or `member`), your mesh address, PEERS and ONLINE counts.
- [ ] **2.2 peers.**
  Do: `nestwork peers` and `nestwork peers --json`
  Expect: one row for the other machine; STATE `online`, LINK `direct` or `relay`, an RTT;
  `coordinator` in NOTES where it is one. JSON has the same machines.
- [ ] **2.3 Idle is not offline.**
  Do: leave the machines idle for 10 minutes, then `nestwork peers`.
  Expect: STATE may show `unknown` (no live link). Then `nestwork ping linux` (or `mac`)
  answers and the next `nestwork peers` shows `online`.
- [ ] **2.4 ping.**
  Do: `nestwork ping linux -c 5 -i 200; echo $?`
  Expect: 5 probes with times, exit 0.
- [ ] **2.5 Unknown peer.**
  Do: `nestwork ping nosuchmachine; echo $?`
  Expect: an error naming the peer, no crash, exit 1.

## 3. Operator rights

Setup: the CLI daemon (not app mode) on `linux` and on `mac`.

- [ ] **3.1 Without operator: clear hint.**
  Do: as your user, before any `set-operator`: `nestwork invite create home`
  Expect: `Rayfish refused the request: permission denied. This user is not a Rayfish operator.
  Run `sudo ray set-operator $USER` once on this machine, then try again.` Exit 1. No code printed.
- [ ] **3.2 Reads still work without operator.**
  Do: `nestwork status; nestwork peers; nestwork ssh-access status`
  Expect: all work.
- [ ] **3.3 Grant once.**
  Do: `sudo ray set-operator $USER`, then `nestwork invite create home` on a coordinator.
  Expect: a code is shown once; exit 0.
- [ ] **3.4 macOS app mode: no operator step.**
  Setup: `mac` runs the signed Rayfish app, connected by your macOS user.
  Do: `nestwork invite list home`
  Expect: works without `set-operator` (app builds of `ray` have no `set-operator`).
- [ ] **3.5 macOS app mode: other user refused.**
  Do: log in as a second macOS user (or `su - otheruser`), run `nestwork invite list home`.
  Expect: `permission denied. The Rayfish app runs the network on this Mac and only takes changes
  from the macOS user who connected it. Connect the Rayfish app as this user, then try again.`

## 4. Invites, join, requests

- [ ] **4.1 Invite and join.**
  Do on a coordinator: `nestwork invite create home --expires 30m`. On a new machine (or after
  `ray leave home` on `linux`): `nestwork join`, paste the code when asked.
  Expect: the code is never in `ps` output or shell history; the join succeeds or says it waits
  for approval.
- [ ] **4.2 Code from a pipe.**
  Do: `pbpaste | nestwork join` (Mac) or `xclip -o | nestwork join` (Linux).
  Expect: same as 4.1.
- [ ] **4.3 Bad code.**
  Do: `echo garbage | nestwork join; echo $?`
  Expect: a local error, nothing sent, exit 2.
- [ ] **4.4 Requests.**
  Do on the coordinator: `nestwork requests list`, then `nestwork requests accept home <id>`.
  Expect: the waiting machine is listed with an id; after accept it is a member.
- [ ] **4.5 Revoke an invite.**
  Do: `nestwork invite create home`, `nestwork invite list home`, `nestwork invite revoke home <id>`,
  then the same revoke again.
  Expect: first revoke works; the second says the invite is unknown or already gone, no crash.
- [ ] **4.6 Hostname with reusable is refused.**
  Do: `nestwork invite create home --reusable --hostname box; echo $?`
  Expect: local error, exit 2.

## 5. Coordinators (decision §11.10, option A)

Two trusted machines hold the network key. Every other machine is a plain member.
Rayfish cannot take a key back. Nestwork has no command to make coordinators or kick;
use `ray`.

- [ ] **5.1 Two coordinators.**
  Do on the first coordinator (`mac`): `ray admin home add linux`, then `ray admin home list`.
  Expect: both machines listed as key-holders. `nestwork peers` shows `coordinator` for both.
- [ ] **5.2 Members only beyond two.**
  Do: join `mac2` with `nestwork invite create home` / `nestwork join`. Do not run `ray admin` for it.
  Expect: `nestwork peers` shows `mac2` without `coordinator`.
- [ ] **5.3 A member can be kicked.**
  Do on a coordinator: `ray kick home mac2`.
  Expect: `mac2` leaves `nestwork peers` on every machine.
  Then bring it back (11.6 and 13.4 need it): on `mac`, `nestwork invite create home`; on `mac2`,
  `nestwork join` and paste the code. If it says it waits for approval: on `mac`,
  `nestwork requests list home`, then `nestwork requests accept home <id>`.
  Expect: `mac2` is back in `nestwork peers`.
- [ ] **5.4 A coordinator cannot be revoked.**
  Do on `mac`: `ray kick home linux`.
  Expect: Rayfish refuses or `linux` stays a key-holder (`ray admin home list`).
  Write down Rayfish's exact message in section 19.
- [ ] **5.5 Recovery = re-create.** Practise it on throwaway networks; `home` stays for the
  rest of this file.
  Setup: on `mac`, `ray create --name spare`, `nestwork invite create spare`; on `linux`,
  `nestwork join` (paste); on `mac`, `ray admin spare add linux`. `spare` now plays a network
  whose coordinator was lost.
  Do: on `mac`, `ray create --name fresh`, `nestwork invite create fresh`; on `linux`,
  `nestwork join` (paste). Then `ray nuke spare --force` on `linux` and on `mac`.
  Expect: `nestwork status` on both lists `fresh` (and `home`), not `spare`. On a real
  recovery, grants (section 6) and shares (section 13) must be made again on the new network.
  Remove `fresh` in section 18.

## 6. Mesh SSH setup

Setup on `linux` (the machine you log in to): `ray ssh on`.

- [ ] **6.1 Grant.**
  Do on `linux`: `nestwork ssh-access grant home mac`, then `nestwork ssh-access status`.
  Expect: mesh SSH on, the port (22 unless changed), `mac` allowed on `home` for any non-root account.
- [ ] **6.2 Not granted.**
  Do on `linux`: `nestwork ssh-access remove home mac`. On `mac`: `nestwork exec linux -- true; echo $?`
  Expect: `linux refused SSH login as <you>. On that machine, allow this one:
  `ray ssh allow <network> <this machine> --user <you>``; exit 255.
  (`nestwork ssh-access grant home mac` on `linux` does the same.)
  Grant again afterwards.
- [ ] **6.3 Login user per peer.**
  Setup: your account on `linux` has another name (or use a second account there).
  Do on `mac`: add to `~/.nestwork/config.toml`:
  ```toml
  [ssh.users]
  linux = "otheruser"
  ```
  then `nestwork exec linux -- whoami`.
  Expect: prints `otheruser`. `nestwork exec linux --user $USER -- whoami` prints your name.
- [ ] **6.4 Mesh SSH port per peer.**
  Do on `linux`: `ray config set ssh-port 2222` and restart mesh SSH (`ray ssh off; ray ssh on`).
  On `mac` (still port 22): `nestwork exec linux -- true`.
  Expect: fails as offline/unreachable with a hint naming `[ssh.ports]`; exit 255.
  Then add to `~/.nestwork/config.toml` on `mac`:
  ```toml
  [ssh.ports]
  linux = 2222
  ```
  Expect: `nestwork exec linux -- true` works. Set the port back afterwards.
- [ ] **6.5 macOS app mode SSH helper.**
  Setup: `mac` in app mode, `ray ssh on` there, grant `linux`.
  Do on `linux`: `nestwork exec mac -- uname`.
  Expect: works once the SSH helper is allowed in System Settings → Login Items; before that, it
  fails with a clear connect error.

## 7. Host keys

- [ ] **7.1 First use.**
  Do on `mac`: `nestwork trust-reset linux`, then `nestwork exec linux -- true`.
  Expect: stderr shows `new host key SHA256:… for "linux" (<endpoint id>) (pinned)` once.
  The next run shows nothing.
- [ ] **7.2 Mismatch.**
  Rayfish's mesh SSH reuses the system sshd ed25519 key, so this changes `linux`'s sshd key too.
  Back it up first, and restore it in 7.4.
  Do on `linux`:
  ```sh
  sudo cp -p /etc/ssh/ssh_host_ed25519_key /etc/ssh/ssh_host_ed25519_key.nwbak
  sudo cp -p /etc/ssh/ssh_host_ed25519_key.pub /etc/ssh/ssh_host_ed25519_key.pub.nwbak
  sudo rm /etc/ssh/ssh_host_ed25519_key /etc/ssh/ssh_host_ed25519_key.pub
  sudo ssh-keygen -q -N '' -t ed25519 -f /etc/ssh/ssh_host_ed25519_key
  sudo ray stop; sudo ray start
  ```
  Then on `mac`: `nestwork ls linux:`.
  Expect: refused: `host key for "linux" (<endpoint id>) changed: pinned SHA256:…, offered SHA256:….
  If this is expected, run `nestwork trust-reset <endpoint id>``. No files listed. Exit 1.
- [ ] **7.3 Reset.**
  Do: run the `nestwork trust-reset <endpoint id>` the message gave, then `nestwork ls linux:`.
  Expect: works and shows a new-host-key notice.
- [ ] **7.4 Restore the old key.**
  Do on `linux`:
  ```sh
  sudo mv /etc/ssh/ssh_host_ed25519_key.nwbak /etc/ssh/ssh_host_ed25519_key
  sudo mv /etc/ssh/ssh_host_ed25519_key.pub.nwbak /etc/ssh/ssh_host_ed25519_key.pub
  sudo ray stop; sudo ray start
  ```
  If `linux` runs sshd, restart it too (`sudo systemctl restart ssh` or `sshd`).
  On `mac`: `nestwork trust-reset linux`, then `nestwork ls linux:`.
  Expect: works; the pinned key is the original one again (`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`
  on `linux` shows the same SHA256 as the notice).

## 8. Files (real `sftp-server`)

Setup on `linux`: `mkdir -p ~/nw-test && printf 'hello\n' > ~/nw-test/a.txt && head -c 3000 /dev/urandom > ~/nw-test/bin.dat && touch ~/nw-test/'with space' ~/nw-test/日本語`.

- [ ] **8.1 ls.**
  Do on `mac`: `nestwork ls linux:nw-test` and `nestwork ls linux:~/nw-test --json`
  Expect: folders first, then names; sizes right; odd names escaped, not raw.
- [ ] **8.2 cat text.**
  Do: `nestwork cat linux:nw-test/a.txt`
  Expect: `hello`.
- [ ] **8.3 cat binary.**
  Do: `nestwork cat linux:nw-test/bin.dat; echo $?`, then
  `nestwork cat --binary linux:nw-test/bin.dat > /tmp/b.dat; cmp /tmp/b.dat <(nestwork exec linux -- cat nw-test/bin.dat)`
  Expect: first refuses to print binary to the terminal; `cmp` prints nothing.
- [ ] **8.4 --max.**
  Do: `nestwork cat --max 3 linux:nw-test/a.txt; echo $?`
  Expect: `hel`, exit 1.
- [ ] **8.5 Errors.**
  Do: `nestwork ls linux:nope`; on `linux` `mkdir ~/nw-test/locked && chmod 000 ~/nw-test/locked`, then `nestwork ls linux:nw-test/locked`.
  Expect: not found; permission denied. No crash.
- [ ] **8.6 Same in the other direction** (`linux` → `mac`): macOS uses `/usr/libexec/sftp-server`.

## 9. Shell

Do every check from `mac` to `linux` and from `linux` to `mac`.

- [ ] **9.1 Open.**
  Do: `nestwork shell linux`
  Expect: your login shell there; `echo $TERM` shows your local TERM; `tty` shows a pty.
- [ ] **9.2 Resize.**
  Do: inside, `stty size`; resize the window; `stty size` again.
  Expect: the numbers follow the window.
- [ ] **9.3 Ctrl-C.**
  Do: `sleep 100`, then Ctrl-C.
  Expect: only `sleep` stops; the shell stays.
- [ ] **9.4 vim.**
  Do: `vim /tmp/x`, type, resize, `:wq`.
  Expect: full-screen editing works; after `:wq` the prompt is clean.
- [ ] **9.5 Ctrl-Z goes to the peer.**
  Do: `sleep 100`, Ctrl-Z, `jobs`, `fg`, Ctrl-C.
  Expect: the remote job is suspended and resumed; nestwork itself never stops.
- [ ] **9.6 `~.` escape.**
  Do: press Enter, then `~.`; then `echo $?`.
  Expect: disconnects; terminal works normally (echo on, line editing); exit 255.
  `~~` at line start sends one `~`.
- [ ] **9.7 Exit status.**
  Do: `nestwork shell linux`, then `exit 3`; `echo $?`.
  Expect: 3.
- [ ] **9.8 Signal from another process.**
  Do: in a second local terminal: `pkill -TSTP -f 'nestwork shell'`; back in the first: `echo $?`.
  Expect: session ends, terminal restored, exit 128+SIGTSTP (146 on macOS, 148 on Linux).
  Same with `pkill -QUIT -f 'nestwork shell'`: exit 131. With `-TERM`: 143.
- [ ] **9.9 Remote killed by a signal.**
  Do: inside the shell: `kill -KILL $$`.
  Expect: exit 137 locally.
- [ ] **9.10 No terminal.**
  Do: `echo 'echo hi; exit 4' | nestwork shell linux; echo $?`
  Expect: warning `stdin is not a terminal; starting the shell on "linux" without a PTY`, then `hi`, exit 4.
- [ ] **9.11 Local failure is 255.**
  Do: `nestwork shell nosuchmachine; echo $?`
  Expect: error, exit 255. `nestwork shell; echo $?` (missing argument) exits 2.

## 10. Exec and quoting under the peer's login shell

Repeat 10.2–10.4 with the login shell on the peer set to each of bash, zsh, fish and tcsh
(`chsh -s $(which fish)` etc. on `linux`; log out of nothing, the next exec uses it).

- [ ] **10.1 Output and status.**
  Do: `nestwork exec linux -- sh -c 'echo out; echo err >&2; exit 7'; echo $?`
  Expect: `out` on stdout, `err` on stderr, exit 7.
- [ ] **10.2 Hostile arguments arrive verbatim.**
  Do: `nestwork exec linux -- printf '[%s]\n' "it's" 'a\b' '!x' '$x' '; echo pwned' '*' '"q"'`
  Expect exactly:
  ```
  [it's]
  [a\b]
  [!x]
  [$x]
  [; echo pwned]
  [*]
  ["q"]
  ```
  No `pwned` line, no file names, no history expansion. Check for bash, zsh, fish, tcsh.
- [ ] **10.3 Newline refused.**
  Do: `nestwork exec linux -- echo "$(printf 'a\nb')"; echo $?`
  Expect: `a command argument contains a newline or carriage return …`, nothing run, exit 2.
- [ ] **10.4 Pipelines need a shell.**
  Do: `nestwork exec linux -- sh -c 'ls / | wc -l'`
  Expect: a number.
- [ ] **10.5 Signals.**
  Do: `nestwork exec linux -- sh -c 'kill -TERM $$'; echo $?`
  Expect: the signal named on stderr, exit 143.
  Do: `nestwork exec linux -- sleep 100`, then Ctrl-C; `echo $?`.
  Expect: remote `sleep` ends (check with `nestwork exec linux -- pgrep sleep`), exit 130.
- [ ] **10.6 stdin.**
  Do: `printf 'a\nb\n' | nestwork exec linux -- wc -l`
  Expect: `2`.
- [ ] **10.7 --timeout.**
  Do: `nestwork exec linux --timeout 2 -- sleep 10; echo $?`
  Expect: stops after ~2 s, exit 255.
- [ ] **10.8 Local failure is 255.**
  Do: `nestwork exec nosuchmachine -- true; echo $?` and, with Rayfish stopped, `nestwork exec linux -- true; echo $?`.
  Expect: 255 both. `nestwork exec linux; echo $?` (no command) exits 2.

## 11. Engine and approvals

Setup: on both machines, a terminal running `nestwork daemon`.

- [ ] **11.1 Start.**
  Expect: `Nestwork engine running.`, a fingerprint `nest:XXXX-XXXX-XXXX-XXXX-XXXX`, the control and link socket paths.
  `ls -ld ~/.nestwork/run` shows `drwx------`; `ls -l ~/.nestwork/run` shows sockets `srw-------`.
- [ ] **11.2 Second daemon refused.**
  Do: `nestwork daemon` in another terminal.
  Expect: `a Nestwork engine is already running for this home …`; exit 1.
- [ ] **11.3 Status.**
  Do: `nestwork engine status`
  Expect: running, same fingerprint, approvals count.
- [ ] **11.4 Pending.**
  Do on `mac`: `nestwork clip push linux`. On `linux`: `nestwork pending`.
  Expect: `mac`'s push fails with `not approved by "linux" … On "linux", run `nestwork approve nest:…``;
  `linux` lists `mac`'s fingerprint (compare with `nestwork engine status` on `mac`) and its claimed name.
- [ ] **11.5 Approve with the full fingerprint.**
  Do on `linux`: `nestwork approve --yes <8-char prefix>; echo $?`
  Expect: refused, exit 2: `--yes needs the full fingerprint`.
  Do: `nestwork approve <8-char prefix>`, answer `n`.
  Expect: shows the full fingerprint and claimed name; `Not approved; nothing changed.`
  Do: `nestwork approve --yes nest:<full fingerprint>`
  Expect: `Approved nest:… as "mac".` `nestwork machines` lists it.
- [ ] **11.6 Deny.**
  Setup: a third engine (`mac2`) pushes to `linux`.
  Do on `linux`: `nestwork deny <its fingerprint>`, then `mac2` pushes again.
  Expect: refused each time; it stays denied until approved.
- [ ] **11.7 Approve with the engine stopped.**
  Do: stop `nestwork daemon` on `linux`, run `nestwork pending`.
  Expect: `(engine not running; using the approvals file directly)` and the list.
- [ ] **11.8 Engine key changed.**
  Do on `linux`: stop the daemon, `mv ~/.nestwork/identity.key /tmp/`, start the daemon (new key).
  On `mac`: `nestwork clip push linux`.
  Expect: `engine key for "linux" changed: pinned …, offered …. If Nestwork was reinstalled there,
  run `nestwork trust-reset <endpoint id>``. Nothing sent.
  Do on `mac`: the `nestwork trust-reset <endpoint id>` from the message, with `nestwork daemon` running.
  Expect: `forgot host key …` and `forgot engine key …; the next link pins the key it offers;
  a key that is not on your approved list stays pending until `nestwork approve``.
  Do on `mac`: `nestwork clip push linux`.
  Expect: works (`linux` kept its approvals file, so it still approves `mac`). Note: a manual
  push goes to the newly pinned engine key even before `mac` approves it (push needs only the
  receiver's approval); `clip pull` and `services` wait for the approval below.
  Do on `mac`: `nestwork services linux`, then `nestwork pending`.
  Expect: refused, `not approved here`; `pending` lists `linux`'s new fingerprint (compare with
  `nestwork engine status` on `linux`). After `nestwork approve --yes <that fingerprint>`,
  `nestwork services linux` works.
  Repeat with `nestwork daemon` stopped on `mac`: first change `linux`'s key again (on `linux`:
  stop the daemon, `mv ~/.nestwork/identity.key /tmp/identity.key.2`, start the daemon), so there
  is a new key to find. Then on `mac`: stop `nestwork daemon`, run the trust-reset, start the
  daemon again, and do the push, services, pending and approve steps above. Same results.
  To go back to the original key afterwards: on `linux`, stop the daemon,
  `mv /tmp/identity.key ~/.nestwork/identity.key` (the key moved first; `/tmp/identity.key.2` is
  the one from the repeat), start the daemon; on `mac`, the trust-reset again. The original key
  was approved in 11.5, so nothing needs approving.
- [ ] **11.9 Files are private.**
  Do: `ls -l ~/.nestwork/identity.key ~/.nestwork/approvals.toml ~/.nestwork/known_peers.toml`
  Expect: all `-rw-------`.

## 12. Clipboard

Setup: both engines running and approved on each other (11.5 both ways).

- [ ] **12.1 Push Mac → Linux.**
  Do: copy text on `mac`; `nestwork clip push linux`.
  Expect: `Sent N bytes to "linux".`; paste on `linux` gives the text.
- [ ] **12.2 Pull Mac ← Linux.**
  Setup on `linux`: `nestwork clip auto on` (needed on Linux, see 12.6).
  Do: copy text on `linux`; on `mac`: `nestwork clip pull linux`.
  Expect: `Copied N bytes from "linux" to this machine's clipboard.`; paste on `mac` gives it.
- [ ] **12.3 Push Linux → Mac and pull Linux ← Mac.**
  Expect: same as 12.1/12.2 the other way (pull from `mac` works with auto off on `mac`).
- [ ] **12.4 Auto mode.**
  A copy is sent once it has sat unchanged for 500 ms, so copies by hand usually all go out.
  Script them.
  Do on `mac`: `nestwork clip auto on`, then
  `for t in one two three; do printf %s "$t" | pbcopy; sleep 0.1; done`; wait 2 s.
  Expect: `linux`'s clipboard holds `three`, and `one`/`two` never arrived (`nestwork clip status`
  on `linux`: received went up by 1). It does not bounce back (`nestwork clip status` on `mac`:
  sent up by 1, nothing received from `linux`).
  Same from `linux` (auto on there): `for t in one two three; do printf %s "$t" | xclip -selection clipboard; sleep 0.1; done`
  (Wayland: `wl-copy` instead of `xclip -selection clipboard`).
- [ ] **12.5 Password managers skipped on macOS.**
  Setup: auto on, on `mac`.
  Do: copy a password from 1Password, then Bitwarden (desktop app), then KeePassXC.
  Expect: `linux`'s clipboard does not change. `nestwork clip push linux` right after says
  `the clipboard holds a concealed copy (from a password manager); it never leaves this machine`.
  Write down any manager whose copy *was* sent.
- [ ] **12.6 Linux has no concealed check.**
  Do on `linux`: `nestwork clip auto on`
  Expect: `Warning: this machine cannot tell password-manager copies apart. With automatic sync on,
  every copy, passwords included, is sent to your approved machines, and they can read this clipboard.`
  `nestwork clip status` says the same in short.
- [ ] **12.7 Linux clipboard readable only in auto mode.**
  Do on `linux`: `nestwork clip auto off`. On `mac`: `nestwork clip pull linux`.
  Expect: refused: `clipboard sharing is off on "linux" … run `nestwork clip auto on` on that machine`.
- [ ] **12.8 X11 and Wayland.**
  Do 12.1 and 12.2 on `linux` once in an X11 session and once in a Wayland session
  (GNOME or KDE). Paste into a native Wayland app (e.g. GNOME Text Editor) and an X11 app.
  Expect: both work. Note: the build uses arboard without its `wayland-data-control` feature,
  so on Wayland it goes through XWayland; write down what fails.
- [ ] **12.9 Size cap.**
  Do: copy 300 KB of text; `nestwork clip push linux`.
  Expect: refused (over 262144 bytes), nothing sent.
- [ ] **12.10 Revoke stops it.**
  Do on `linux`: `nestwork revoke <mac fingerprint>`. On `mac`: `nestwork clip push linux` and
  copy something with auto on.
  Expect: push refused (`not approved by "linux"`); auto copies do not arrive.
  `nestwork clip status` on `mac` shows the last error.

## 13. Services and share

- [ ] **13.1 Local table.**
  Setup on `linux`: `python3 -m http.server 3000 --bind 0.0.0.0 &` and `python3 -m http.server 3001 --bind 127.0.0.1 &`.
  Do: `nestwork services`
  Expect: columns PORT, BIND, ADDRESS, PROCESS, MESH. 3000 is `wildcard`, MESH `not shared`;
  3001 is `loopback`, MESH `no (loopback only)`; a hint to use `nestwork forward`.
- [ ] **13.2 Share.**
  Do on `linux` (operator): `nestwork share 3000`
  Expect: shows the rule before it is sent (`inbound allow TCP 3000, network "home", from any machine on "home"`),
  `Done`, the address `[<mesh ip>]:3000`, and how to undo it. On `mac`: `curl -g 'http://[<linux mesh ip>]:3000/'` works.
  `nestwork services` on `linux` shows MESH `shared: any peer on "home"`.
- [ ] **13.3 Share twice.**
  Do: `nestwork share 3000` again.
  Expect: `already open …; nothing changed.` `ray firewall show` has one rule for 3000.
- [ ] **13.4 Share one peer.**
  Do: `nestwork unshare 3000`, then `nestwork share 3000 --peer mac`.
  Expect: works from `mac`, not from `mac2`. The output notes the rule applies to every device of that Rayfish user:
  if `mac2` is paired with `mac` (same Rayfish user, `your device` in `nestwork peers`), `mac2` gets in too.
  For this check, use a `mac2` that is not one of your paired devices.
- [ ] **13.5 Loopback refused.**
  Do: `nestwork share 3001; echo $?`
  Expect: refused (loopback only), suggests `nestwork forward`, nothing sent.
- [ ] **13.6 Deny rule kept unless asked.**
  Do: `ray firewall add in deny -p tcp -P 3000 --network home`, then `nestwork share 3000`.
  Expect: refused, naming the deny rule and `--replace-deny`. With `nestwork share 3000 --replace-deny`: works and says unshare will not bring the deny back.
- [ ] **13.7 Unshare.**
  Do: `nestwork unshare 3000`, then `nestwork unshare 3000` again.
  Expect: first removes the rule; second says there is no matching rule. `curl` from `mac` fails.
- [ ] **13.8 Suggested rules come back.**
  Setup: `linux` joined `home` with auto-accept of suggested rules (`ray join … --auto-accept-firewall`,
  or `ray firewall auto-accept home on`).
  Do on the coordinator: `ray firewall suggest home --subject linux --allow tcp:3000`.
  On `linux`: `nestwork unshare 3000`.
  Expect: the suggested rule is not removed; the output says it comes from the coordinator and to run
  `ray firewall auto-accept <network> off`, then `ray firewall remove <rule>`.
  Do that; then `ray firewall pending home` lists the suggestion and it is not installed again.
- [ ] **13.9 Network named `any`.**
  Setup: a network named `any` (`ray create --name any`), only that network on the machine, or pass it.
  Do: `nestwork share 3000 --network any; echo $?`
  Expect: refused: `a network named "any" cannot be shared …`; exit 2; nothing changed.
- [ ] **13.10 services of a peer.**
  Setup: engines approved both ways.
  Do on `mac`: `nestwork services linux`
  Expect: PORT, BIND, PROCESS rows including 3000 and 3001. With `nestwork daemon` stopped on `mac`:
  says to start `nestwork daemon`, exit 3. With `mac` not approved on `linux`: refused, names `mac`'s fingerprint.

## 14. Forward

Setup on `linux`: a database on `127.0.0.1:5432` (e.g. `docker run -p 127.0.0.1:5432:5432 -e POSTGRES_PASSWORD=x postgres`,
or any service bound to 127.0.0.1).

- [ ] **14.1 Forward.**
  Do on `mac`: `nestwork forward linux:5432`
  Expect: `Forwarding 127.0.0.1:5432 and [::1]:5432 to port 5432 on linux (…). Press Ctrl-C to stop.`
  and `Other users of this machine can connect to it while it runs.`
  `psql -h 127.0.0.1 -U postgres` and `psql -h ::1 -U postgres` connect.
- [ ] **14.2 Bound to loopback only.**
  Do on `mac`: `lsof -nP -iTCP:5432 -sTCP:LISTEN`
  Expect: only `127.0.0.1:5432` and `[::1]:5432`. From `linux`, `<mac mesh ip>:5432` does not connect.
- [ ] **14.3 Other local port.**
  Do: `nestwork forward linux:5432 --local 15432`, and `--local 0`.
  Expect: listens on 15432; with 0, on a free port it prints.
- [ ] **14.4 Port busy.**
  Do: start 14.1 twice.
  Expect: the second says `127.0.0.1:5432 is already in use by another program; choose another local port with --local <port> (0 picks a free one)`; exit 1.
- [ ] **14.5 Ctrl-C and rebind.**
  Do: Ctrl-C the forward; `echo $?`; start it again at once.
  Expect: `Stopped.`, exit 0; the restart binds the same port without error. If it says
  `… is already in use, but nothing answers there: a recent forward on this port may still be closing`,
  write down how long until it binds.
- [ ] **14.6 Remote port closed.**
  Do: `nestwork forward linux:5999 --local 0`, connect to it with `nc 127.0.0.1 <port>`.
  Expect: that connection closes with `connection 1 to port 5999 failed: … refused`; the forward keeps running.
- [ ] **14.7 Peer goes away.**
  Do: with a forward open, `sudo ray stop` on `linux`.
  Expect: new connections fail with a message; no hang. Ctrl-C still stops it.

## 15. Offline, sleep, relay, timeouts

- [ ] **15.1 Peer shut down.**
  Do: power off `linux`. On `mac`: `nestwork peers`, `nestwork ping linux`, `nestwork exec linux -- true`,
  `nestwork clip push linux`, `nestwork services linux`. Time each with `time`.
  Expect: peers shows `offline` or `unknown`; each command fails with a clear message within ~15 s;
  exec exits 255. Write down the times.
- [ ] **15.2 Laptop sleep.**
  Do: open `nestwork shell linux` from `mac`, close the lid for 2 minutes, open it.
  Expect: the session ends (connection lost, exit 255) or carries on; the terminal is restored. `nestwork daemon` keeps running and works after wake.
- [ ] **15.3 Relay.**
  Do: put `mac` on a phone hotspot. `nestwork peers` (LINK column), then `nestwork shell linux`,
  `nestwork cat linux:nw-test/bin.dat --binary > /dev/null`, `nestwork clip push linux`.
  Expect: LINK `relay` (or `direct` if hole punching worked); all work; write down the RTT and
  whether typing in the shell feels usable.
- [ ] **15.4 Rayfish stopped mid-use.**
  Do: `sudo ray stop` on `mac` while `nestwork daemon` runs; `nestwork clip push linux; echo $?`; `sudo ray start`.
  Expect: `Rayfish is not running`, exit 3; after start, push works without restarting the engine.
- [ ] **15.5 Hung host (Linux only).**
  The mesh is IPv6 on Rayfish's TUN device, and Rayfish rewrites the mesh SSH port in user space
  before the kernel sees the packet, so `iptables` (IPv4) or a rule on port 22 blocks nothing.
  Drop all mesh TCP on the TUN device instead.
  Do on `linux`: find the device: `ip -6 -br addr | grep rayfish` (named `rayfish0`, `rayfish1`, …;
  it carries the ADDRESS `nestwork status` shows). Then
  `sudo ip6tables -I INPUT -i rayfish0 -p tcp -j DROP` (your device name).
  On `mac`: `time nestwork exec linux -- true; echo $?`.
  Expect: times out in about 10 s with a message naming the timeout; exit 255.
  Undo on `linux`: `sudo ip6tables -D INPUT -i rayfish0 -p tcp -j DROP`. Then `nestwork exec linux -- true` works again.
  Skip this check on macOS.

## 16. Trust reset

- [ ] **16.1** Do: `nestwork trust-reset linux`; `nestwork trust-reset nosuch; echo $?`.
  Expect: first prints `forgot host key SHA256:… of "linux" (<endpoint id>); the next connection pins the key it offers`
  and, if `mac` has linked to `linux`'s engine, `forgot engine key nest:… of "linux" (<endpoint id>); …`;
  second prints `no pinned host key or engine key for "nosuch" (in …/known_peers.toml and …/approvals.toml)`, exit 1.
  After the first, `nestwork services linux` works at once if `linux`'s engine key did not
  change (approvals are kept by key). Only a changed key shows as pending on `mac` until you approve it.

## 17. Known limits (check they are still true, and documented)

- [ ] **17.1 Same-user programs reach the control socket.**
  Do: `python3 -c "import socket; s=socket.socket(socket.AF_UNIX); s.connect('$HOME/.nestwork/run/control.sock'); print('connected')"`
  Expect: `connected` (accepted v1 limit, plan §11.6). As another local user: refused / permission denied.
- [ ] **17.2 Any local user can read Rayfish status.**
  Do: as another local user: `nestwork status`.
  Expect: works (Rayfish allows reads to everyone; not a Nestwork leak).
- [ ] **17.3 Windows is out of scope.** Nothing to test. Do not ship to Windows.

## 18. Clean up

- [ ] Stop the engines (Ctrl-C), `nestwork unshare` any test ports, `ray ssh deny home mac` if you
  do not want the grant, remove test networks (`ray nuke fresh --force`, `ray nuke any --force`),
  remove `[ssh.users]` / `[ssh.ports]` test entries, `rm -r ~/nw-test` on `linux`.

## 19. Results

| Date | Machines + modes | Section | Result | Notes / exact messages |
|---|---|---|---|---|
| | | | | |
