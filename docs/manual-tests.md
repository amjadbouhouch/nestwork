# Nestwork manual tests

Hand checks on real machines. They prove what the automated tests cannot (plan §7):
the real Rayfish daemon, real mesh SSH, the real `sftp-server`, real clipboards,
real terminals and real networks. The automated end-to-end test
(`crates/nest-cli/tests/e2e.rs`) covers the same flow against fakes.

Run them after [§9 step 0](rayfish-test-guide.md) showed Rayfish v0.5.21 works on
your machines. Tick each box. Write down anything that differs in section 21.

## 0. Setup

Machines:

| Name in this file | What | Rayfish |
|---|---|---|
| `mac` | macOS, your user | v0.5.21: once as the signed app (app mode), once as the CLI daemon (`ray up`) |
| `linux` | Linux desktop (X11 session, then Wayland session) | v0.5.21 CLI daemon |
| `mac2` (optional) | a second Mac, or a third machine of any kind | v0.5.21, for section 5 |

Both machines:

1. Build: `cargo build --release -p nest-cli` in this repo (by package: a release build of the whole
   workspace is refused, because it would include test-only code). Put `target/release/nestwork` on
   your `PATH`.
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
  Write down Rayfish's exact message in section 21.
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

Windows peers run PowerShell instead: checks in [windows-peer-test.md](windows-peer-test.md)
section B2, background in [exec-windows.md](exec-windows.md).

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

Run this section on a closed network: `nestwork close home` on `linux` first (`nestwork join`
opens the network it joins; [lan-access.md](lan-access.md)). Open it again afterwards with
`nestwork open home`.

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

## 19. Menu bar app

What only a person can check: the real menu, the macOS password dialog, open at login, the
windows, the clipboard and Gatekeeper. Build and install by [app-install.md](app-install.md).
Texts in backticks are exactly what the code shows (`…` stands for a value).

Machines:

| Name | What | Rayfish |
|---|---|---|
| `mac` | this Mac, your user | standalone v0.5.21, already set up (you are its operator) |
| `fresh` | a Mac or macOS VM where Rayfish was never installed, any admin user | none |
| `linux` | as in section 0, on `home` | v0.5.21 CLI daemon |
| `appmac` (optional) | a Mac with `/Applications/Rayfish.app` | the Rayfish app, connected |

Rayfish is one system daemon per Mac with **one** operator account (`operator_uid`,
rf:src/config/schema.rs:743-749). A second user account on `mac` therefore is not a fresh
machine: it sees `mac`'s networks, and **Grant access** there moves the operator to that account
(your own account then needs **Grant access** again). Use `fresh` for 19.10-19.17; 19.18 covers the
second account on purpose.

Setup on `mac`: stop any terminal `nestwork daemon` (Ctrl-C) so the app's engine LaunchAgent is
the engine. Open `/Applications/Nestwork.app`.

### Menu on `mac`

- [ ] **19.1 Icon, one copy.**
  Expect on the first open: one menu bar icon (three joined dots, dark/light follows the menu
  bar) and the Nestwork window (M-R3; 19.44 covers the Dock icon). Close the window.
  Do: open the app a second time (`open -n /Applications/Nestwork.app`).
  Expect: the running app opens its Nestwork window; the second start exits; still one icon.
- [ ] **19.2 Engine first start.**
  Expect (no engine LaunchAgent yet): `Nestwork engine is not running` and **Restart engine**.
  Do: click **Restart engine**.
  Expect: `Restarting engine…` (greyed), then both rows go away within ~5 s.
  `launchctl print gui/$(id -u)/app.nestwork.Nestwork.engine | grep state` shows `state = running`;
  `ls -l ~/Library/LaunchAgents/app.nestwork.Nestwork.engine.plist` exists and names
  `/Applications/Nestwork.app/Contents/MacOS/Nestwork`.
- [ ] **19.3 Rows.**
  Expect, top to bottom: a row with `Nestwork` in bold, `Connected` in small grey text under it
  and a switch on the right, turned on; a line; `This Mac: <host>.home.ray`; a line; the devices
  under `Devices on <network>`; `Add a device…`; `Open Nestwork…`; `Open at login`; `Nestwork <version> · Rayfish 0.5.21`;
  `Quit Nestwork`. Hover the icon: tooltip `Nestwork — connected`.
  Write down if the first row shows as a plain `✓ Nestwork — Connected` row instead of the switch
  (the switch view was not attached) and whether it changes after closing and opening the menu.
- [ ] **19.4 Device rows.**
  Expect: `linux` as a green dot and `linux — linux.home.ray — Connected`; its submenu starts with
  `Direct link, <n> ms round trip` (or `Relayed link, …`), greyed. A device that is off shows a
  grey dot and `<name> — <name>.home.ray — Not connected`, submenu `No live link`.
  Stop `linux`'s Rayfish (`sudo ray stop` there): the row turns grey `… — Not connected` without
  reopening the app (write down how long it took); `sudo ray start` brings it back.
  Two devices with the same name show `<name> (<short id>)`.
- [ ] **19.4a Idle devices are checked when the menu opens.**
  Prepare: a device Rayfish lists as idle (`ray status` on `mac` shows it without a link; wait a
  few minutes after the last traffic to it). Close the menu.
  Do: open the menu.
  Expect: its row shows a grey ring and `<name> — <name>.home.ray — Checking…` (write down if it
  shows `Not checked` for a moment first: the check then started from the tray click, which Tauri
  delivers after the menu opened, not from the start of menu tracking), then within 8 s a
  green dot and `Connected` (submenu `Answered a ping`) if the device is up, or a grey dot and
  `Not connected` (submenu `No answer to a ping`) if it is off. The menu never freezes while it
  checks. Close and open the menu again within a minute: no new `Checking…` (one check per
  device per minute). Keep the menu open for more than a minute after the answer: the row turns
  to a grey ring and `Not checked` (unless Rayfish now reports a link).
  With more than 4 idle devices: all show `Checking…`, and every one gets its answer (at most 4
  are pinged at the same time, the others wait their turn; the limit is unit-tested in nest-ui).
- [ ] **19.4b Top three and All devices.**
  With more than 3 devices on `home`: 3 device rows under `Devices on home`, `Connected` ones
  first, then by name; then `All devices (<n>)` with every device listed under `home` (a device
  on several networks is listed under the first one only), each with its own submenu; `<n>` is
  exactly the number of rows in it. With 3 or fewer, no `All devices` row. With more than 100
  devices on one network: `All devices (100)` and under it `<n> more devices — run `nestwork peers``.
- [ ] **19.5 Copy name / Copy IPv6 address.**
  Do: `linux` row → **Copy name**, then in Terminal: `pbpaste; echo '|'`.
  Expect: exactly `linux.home.ray|` (no space, no newline before `|`), and
  `ping6 -c1 linux.home.ray` answers (the shown name resolves).
  Do: **Copy IPv6 address**, `pbpaste; echo '|'`.
  Expect: exactly `linux`'s address as `ray status` shows it, then `|`.
  Same for the `This Mac: …` row (this Mac's name and address); `This Mac: <name>` is exactly
  the copied name.
- [ ] **19.6 Connected switch.**
  Do: click the switch.
  Expect: the switch greys out at once, then the line says `Disconnecting…` (switch off, grey),
  then `Disconnected` with the switch off and clickable, and
  `Standby: mesh traffic off; peers still see this Mac`; tooltip
  `Nestwork — standby (mesh traffic off; peers still see this Mac)`. The menu may close when
  the `Standby` line comes (a new row rebuilds the menu). On `linux`: `ray status` still lists
  `mac`; `ping6 -c2 <mac's mesh address>` gets no reply. No password dialog.
  Do: click the switch again.
  Expect: `Connecting…`, then `Connected` with the switch on; `ping6` from `linux` works again.
  Do: click the switch twice quickly. Expect: one change only (the second click finds it busy).
  Do: with VoiceOver on (Cmd-F5), move to the switch. Expect: it is read as
  `Nestwork connection`, switch, on/off.
- [ ] **19.7 Engine stopped.**
  Do: `launchctl bootout gui/$(id -u)/app.nestwork.Nestwork.engine`
  Expect within ~5 s: `Nestwork engine is not running` and **Restart engine**; the device rows stay
  (the app reads Rayfish itself every 5 s); tooltip ends in `; engine not running`.
  Do: **Restart engine**. Expect: as 19.2.
- [ ] **19.8 Open at login.**
  Do: click `Open at login`.
  Expect: check mark; `~/Library/LaunchAgents/app.nestwork.Nestwork.app.plist` exists.
  Do: log out and in. Expect: the icon is back without opening the app, and no window and no
  Dock icon (the plist's `ProgramArguments` end with `--autostart`).
  Do: click `Open at login` again, log out and in.
  Expect: no check mark, the plist is gone, no icon after login; the engine still runs
  (`launchctl print gui/$(id -u)/app.nestwork.Nestwork.engine | grep state`). Open the app again.
- [ ] **19.9 Quit keeps the engine.**
  Do: **Quit Nestwork**.
  Expect: the icon goes. `launchctl print gui/$(id -u)/app.nestwork.Nestwork.engine | grep state`
  still says `state = running`; from `linux`, `nestwork services mac` still answers. Open the app again.

### Setup on `fresh`

Install the app there by app-install.md (copy the bundle: section 6 of that file, Gatekeeper).

- [ ] **19.10 Gatekeeper and translocation.**
  Do: copy `Nestwork.app` to `fresh` through a browser download or AirDrop (quarantined) and open
  it from Downloads.
  Expect: macOS refuses it until right-click → Open (or System Settings → Open Anyway). Opened
  from Downloads, the engine step (or **Restart engine**) fails with
  `Move Nestwork to Applications first, then open it again from there.`
  Move it to `/Applications` and continue from there.
- [ ] **19.11 Before setup.**
  Expect: menu `Rayfish is not installed`, **Set up Rayfish…**, `Connected` greyed; tooltip
  `Nestwork — Rayfish not installed`.
- [ ] **19.12 Cancel the password dialog.**
  Do: **Set up Rayfish…**. Window `Set up Nestwork`, heading `Install Rayfish`, button
  **Install Rayfish…**. Click it.
  Expect: `Waiting for the administrator password…` and exactly **one** macOS dialog whose text is
  `Nestwork wants to install Rayfish 0.5.21, the network service it uses, and let your account control it.`
  Do: **Cancel**.
  Expect: `Nothing was changed.` No `/usr/local/bin/ray`, no
  `/Library/LaunchDaemons/com.rayfish.vpn.plist`, `/private/var/tmp/nestwork-ray.*` gone.
- [ ] **19.13 Wrong password three times.**
  Do: **Install Rayfish…** again, type a wrong password three times.
  Expect: the dialog closes after the third try; `Nothing was changed.` (S-M3 maps -60005/-60006 to
  this; confirm it here and write down what macOS did). Nothing installed (as 19.12).
- [ ] **19.14 No network.**
  Do: turn Wi-Fi off (and unplug Ethernet); **Install Rayfish…**, enter the password.
  Expect: `Downloading Rayfish failed; nothing was installed. Check the network connection and try again.`
  Optional, slow network (Network Link Conditioner, "Very Bad Network"): either the install finishes,
  or after 6 minutes `Rayfish setup did not finish within 360 s; it may still be running. Check again in a moment.`
  and **Check again** shows the real state. Turn the network back on.
- [ ] **19.15 Install, create `home`.**
  Do: **Install Rayfish…**, password.
  Expect: one dialog; `Rayfish is installed.`; then the network step (`Create a network` /
  `Join with a code`). `ray --version` → 0.5.21; `ls -l /usr/local/bin/ray` → `root wheel`,
  `-rwxr-xr-x`; `ray status` works **without** sudo (operator set).
  Do: `Create a network`, name `home` (prefilled), **Create network**.
  Expect: `Creating the network…`, `Starting the Nestwork engine…`, then `All set` and
  `Created the network “home”; this Mac (<ipv6>) coordinates it. Add devices with “Add a device…” in the menu.`
  `~/Library/LaunchAgents/app.nestwork.Nestwork.engine.plist` exists, engine `state = running`;
  the menu shows `This Mac: …` and `Add a device…`. Total password dialogs in 19.15: one.
- [ ] **19.16 Join with a code.**
  Setup: on `fresh`, leave `home` (`ray leave home`); menu shows `Not on a network yet` and
  `Join a network…`. On `mac`: **Add a device…** (the Nestwork window's `Add a device` page) →
  **Create invite** for `home`; **Copy**.
  Do on `fresh`: **Join a network…**.
  Expect: the Nestwork window on its `Add a device` page (no other window) with
  `This Mac is not on a network yet.` (no (i) button),
  `Checking Rayfish…`, then the tabs `Join with a code` (selected) and `Create a network`.
  Do: paste the code with a space in the middle and a line break at the end, **Join**.
  Expect: the field empties at once; `Joining… (this can take up to 30 seconds)`; then `All set`,
  `Joined “home”. This Mac's address there is <ipv6>.` and **Continue**. The menu shows `mac`.
  **Continue** shows the invite part of the page (19.19), with `home` not in the picker
  (19.24).
- [ ] **19.17 Wrong code, used code, already joined.**
  Do: paste a code with one character changed.
  Expect: `invalid invite code: checksum mismatch (was it copied in full?)` (or another
  `invalid invite code: …` reason), shown at once: the code is checked locally.
  Do: paste the code used in 19.16 again (single use).
  Expect: Rayfish's refusal as one error line; write it down.
  Do: with the page open, join in Terminal first (`ray join <a fresh code>`), then paste the same
  code on the page and **Join** before the page turns to the invite part.
  Expect: an error line with Rayfish's `already in this network as '…'`
  (rf:src/daemon/mesh/runtime.rs:313); nothing else changes.
- [ ] **19.18 Second account on `mac`.**
  Do: log in as another user on `mac`, open the app.
  Expect: the menu shows `mac`'s networks (one Rayfish daemon per Mac). `Connected` → the error
  `Could not change: …` (not authorized). The Setup window offers `Allow access` /
  **Grant access…**; dialog `Nestwork wants to let your account control Rayfish, the network service it uses.`
  Only if you accept that your main account loses operator access: grant, then back in your main
  account use **Grant access…** once to take it back.

### Add a device page: invite (`mac`, coordinator of `home`; M-R4)

The menu's **Add a device…** opens the Nestwork window on its `Add a device` page (19.35), which
holds the invite flow; no other window opens. In 19.19-19.24, **Add a device…** means that menu row.

- [ ] **19.19 Create.**
  Do: **Add a device…**; the `Network` picker lists only networks this Mac coordinates; network
  `home`, name empty, **Create invite**.
  Expect: the code with `Expires in 24 hours` under it (no hint line above it). No QR yet. Under
  `Unused invites` the invite with `shown above` and **Revoke**. With a name `box`: the line ends
  in `· joins as “box”`, and the row says `for “box”`.
  Do: **Create invite** again. Expect: a new code replaces the first; the first invite is still
  listed, without `shown above`, with **Revoke**.
  Do: click the (i) next to `Create an invite, then enter its code on the new device.`, then press
  Esc. Expect: `On the new device, choose Join a network… in Nestwork's menu and paste the code, or run “nestwork join” there. A code works once and expires in 24 hours. Share it only with the person setting up that device; it shows only while this page is open.`
  appears under the line, and goes away on Esc or a second click (Tab reaches the (i) with a
  visible focus ring).
- [ ] **19.19a Only unused invites (M-R7).**
  Setup: on `home`, besides an unused invite, one used (19.16), one revoked (19.23) and one
  expired (`ray invite create --expires 1m`, wait 2 minutes); `nestwork invite list home` lists
  all of them.
  Do: open `Add a device`.
  Expect: under `Unused invites` only the unused ones, newest first, each with **Revoke**; no
  `Used`, `Revoked` or `Expired` row. With no unused invite (revoke them all): no `Unused
  invites` heading at all.
- [ ] **19.20 QR.**
  Do: **Show QR code**; scan it with a phone camera.
  Expect: button `Hide QR code`; the phone shows exactly the code text from the window.
- [ ] **19.21 Copy stays private.**
  Setup: a clipboard history app (Maccy, Raycast clipboard history, Paste, …) running;
  `nestwork clip auto on`; note `nestwork clip status` `Sent:`.
  Do: **Copy**.
  Expect: `Copied.`
  `pbpaste` gives the code. The history app does not list it. After 2 s, `nestwork clip status`
  `Sent:` is unchanged and `linux`'s clipboard did not change. `nestwork clip auto off` afterwards.
- [ ] **19.22 Leaving the page or closing the window drops the code.**
  Do: with a code shown, choose **Add a device…** in the menu, then click the Dock icon (19.44),
  then open Nestwork.app again from Finder. Expect: each time the window comes to the front,
  still on `Add a device`, and the code stays (the page was already shown).
  Do: click `Devices` in the sidebar, then `Add a device`.
  Expect: no code and no QR on screen; under `Unused invites` the invite with
  `expires in …` and a **Revoke** button (no `shown above` tag).
  Do: create a code, close the window, then **Add a device…** again. Expect: the same.
  Do: create a code, then reload the page (right-click in the window → **Reload**, where the
  webview offers it). Expect: no code and no QR; the invite listed without `shown above`. Rust
  dropped the code too: Copy and QR now fail with `There is no invite code to copy.` /
  `There is no invite code to show.` (the page offers neither button without a code; the
  `add_page_secrets_follow_the_page` and invite service tests check this).
  `grep -r <first 6 characters of the code> ~/Library/Logs/Nestwork` finds nothing.
- [ ] **19.23 Revoke.**
  Do: **Revoke** on that row.
  Expect: `Invite revoked.`; the row leaves the list (the heading too when it was the last). Joining
  with that code (19.16 steps) fails. Revoke on the current invite (**Revoke** next to the code) works the same.
- [ ] **19.24 Not a coordinator.**
  Do on `fresh` (after 19.16 it is a member of `mac`'s `home`, not a coordinator): **Add a device…**.
  Expect: `This Mac is not a coordinator of “home”; ask a coordinator (<mac's Rayfish id>) for an invite.`
  (the 10-hex id `ray status` shows for `mac`). No `Network` picker, no **Create invite**.

### Approvals window (`mac`)

- [ ] **19.25 Join request without invite.**
  Do on `linux`: `ray leave home`, then `ray join <home's network key>` (`ray status` on `mac`
  prints it after `join`, rf:src/cli/status.rs:893-899).
  Expect on `mac` within ~5 s: menu row `1 waiting for approval…`.
  Do: click it.
  Expect: window `Approvals — Nestwork`, heading `Waiting for approval`; under `Join requests`,
  `Network “home”` with a row `claims to be “linux”` · `Rayfish id <id>` · `waiting …`.
  The click alone approved nothing.
- [ ] **19.26 Confirm step.**
  Do: **Approve…**.
  Expect: `Approve join request <id> on “home”? It claims to be “linux”; it joins the network.` with
  **Cancel** and **Approve**. **Cancel** → nothing sent, the row stays.
  Do: **Approve…** → **Approve**.
  Expect: `Approved join request <id> on “home”.` (maybe with ` Rayfish: …`); the menu row goes;
  `linux` is a member. Repeat with **Deny…** → **Deny**: `Denied join request <id> on “home”.`
- [ ] **19.27 Already handled.**
  Do: make a new request (19.25), open the window, then in Terminal
  `nestwork requests accept home <id>`; now click **Approve…** → **Approve** in the window.
  Expect: `Join request <id> on “home” was already handled; the list was refreshed.`
- [ ] **19.28 Engine approvals.**
  Setup: give `linux` an engine key `mac` has not approved: on `linux`, stop the daemon,
  `mv ~/.nestwork/identity.key /tmp/identity.key.app`, start it (as in 11.8; move the key back afterwards).
  On `mac`: `nestwork trust-reset <linux endpoint id>` so the new key is pinned, not refused.
  Do on `linux`: `nestwork services mac`.
  Expect on `mac`: menu `1 waiting for approval…`; window section `Nestwork engines` lists the full
  fingerprint `nest:…`, `claims to be “linux”`, `claims Rayfish id …`, `first seen …`.
  Do: **Approve…**. Expect: `Approve engine nest:…? It claims to be “linux”. Approved engines can use this Mac's clipboard sync and services.`
  → **Approve** → `Approved engine nest:….`; `nestwork machines` lists it; `nestwork services mac` on `linux` works.
  With nothing waiting: `No engines waiting.`

### Rayfish app mode (`appmac`, optional)

- [ ] **19.29 App mode.**
  Expect: menu `The Rayfish app manages this connection`, **Open Rayfish**, `Connected` greyed;
  tooltip `Nestwork — managed by the Rayfish app`. **Open Rayfish** opens Rayfish.app.
  The Setup window shows `Rayfish app` with **Open Rayfish**; no install button, no password dialog.

### Deferred from reviews

- [ ] **19.30 Invite code dropped on window close.** Covered by 19.22; also close with ⌘W and with
  the red button, and quit the app with the `Add a device` page open: reopening never shows the
  old code.
- [ ] **19.31 Window focus from the menu.**
  Do: open the Setup (or Approvals, Nestwork) window, click a Terminal window so it covers it, then
  choose the same menu row again.
  Expect: the existing window comes to the front with keyboard focus; no second window. Write down
  any case where it stays behind other apps.

### Nestwork window (`mac` on `home` with `linux`; M-R2)

- [ ] **19.32 Open.**
  Do: menu **Open Nestwork…** (above `Open at login`).
  Expect: one window titled `Nestwork`: a sidebar with `Devices` (selected), `Files` and `Add a device`,
  and at its bottom a switch, on (green), with `Connected`; a search box; first `mbp`-style row for this Mac with
  `This Mac`; then `DEVICES ON HOME` with `linux`, its `.ray` name (or its IPv6 address when the menu
  shows no `.ray` name for it) and the same state word as its menu row. Choose **Open Nestwork…**
  again with the window behind Terminal: the same window comes to the front, no second one. In a
  network with more than three devices, **All devices (N)** ends with a line and `Open Nestwork…`,
  which does the same.
- [ ] **19.33 Same words as the menu, live.**
  Do: compare each device's dot and state word with its menu row; then on `linux` run `ray down`
  (or stop its daemon) and wait (the engine polls every 5 s).
  Expect: the window changes without a click, to the same word the menu shows (`Not connected`, or
  `Not checked` once Rayfish marks it idle). `ray up` on `linux` brings `Connected` back.
  An idle device shows `Checking…` when the window opens or comes back to the front (click another
  app, then the window), as when the menu opens: at most once a minute per device.
  A device can show `Not checked` next to a finished ping result beside its **Ping** button: the
  window's Ping does not change the state word (same word as the menu).
- [ ] **19.34 Detail, Copy, Ping.**
  Do: click `linux`. Expect (M-R7): its name, dot and state word; the buttons **Ping** and
  **Copy name** (each with an icon; **Copy name** only when the menu shows a `.ray` name) and no
  hint text; a closed `Details`. Do: open `Details`. Expect: `ADDRESSES` with `Name`
  (`linux.home.ray`) and `IPv6`, each with **Copy**; `LINK` with the menu's link line; `NETWORKS`
  with `home` and `Rayfish id` (10 hex). Select another device: `Details` stays open; it stays so
  until the window closes.
  Do: **Copy name**, then each **Copy**, then `pbpaste` after each. Expect: `Copied` for a moment;
  `pbpaste` prints exactly that name / address. Do: **Ping**, then click it again at once.
  Expect: the button reads `Pinging…` and stays disabled; then one result beside it, the average
  round trip (`9 ms`; with lost probes `9 ms · 1 of 5 lost`) and a closed `Ping details`. Open it:
  a bar per probe, `Probe 1: … ms` … `Probe 5: …`,
  `5 of 5 probes answered (0% lost); round trip min …, avg …, max ….` and `Direct link on home`
  (or `Relayed link on home`); `nestwork ping linux -c 5` gives similar times; the double click
  gave one result, not two. With `linux` down: `No reply` in red (its `Ping details` say
  `No reply to any of the 5 probes.`) or `The ping did not finish: …` in red. Select `This Mac`:
  **Copy name** only, no **Ping**; its `Details` have no `LINK`.
  With five or more devices: click **Ping** on five of them within 2 s (a ping of 5 probes 0.5 s
  apart lasts about 2.5 s). Expect: four show `Pinging…`; the fifth says
  `4 pings are already running in this window. Try again when one ends.` and its button works again.
- [ ] **19.35 Add a device.**
  Do: menu **Add a device…**. Expect: the Nestwork window on `Add a device` with the text
  `Create an invite, then enter its code on the new device.` and an (i) button
  and the invite part (19.19); no other window opens. On `fresh` with no network, the menu's
  **Join a network…** opens the same page with the join part (19.16).
- [ ] **19.35a Connected switch in the window (M-R4).**
  Do: with the menu's switch on, click the switch at the bottom of the window's sidebar.
  Expect: it greys at once, then `Disconnecting…`, then off with `Disconnected` and clickable;
  the menu's switch shows the same. Click the menu's switch: the window's switch goes through
  `Connecting…` to on with `Connected` without a click in the window. Click the window's switch
  twice quickly: one change only (the second click finds it busy).
  Do: as the second account of 19.18, click the window's switch.
  Expect: `Could not change: …` under the window's switch, and the same line under the menu's
  switch. In app mode (19.29) or with Rayfish stopped, the window's switch is greyed as the menu's.
- [ ] **19.36 Search.**
  Do: type part of a name, a `.ray` name, an IPv6 address part and part of a short id (the 10 hex
  shown as `Rayfish id`; the full endpoint id is not searched).
  Expect: only matching devices stay, group titles of empty groups disappear; `No device matches.`
  when none does; clearing the box brings the full list back.
- [ ] **19.37 Down states.**
  Do: `launchctl bootout gui/$(id -u)/app.nestwork.Nestwork.engine` with the window open.
  Expect within ~5 s: `Nestwork engine is not running` above the list; the list stays (the app's own
  Rayfish reading). Then **Restart engine** in the menu: the line goes away. Stop Rayfish
  (`sudo launchctl bootout system/<rayfish label>`): `Rayfish is not running`,
  `No reading of Rayfish's status, so no devices are listed`; the `Add a device` button is disabled.
  Start both again afterwards.

### Send files (`mac` ↔ `win2`, both on `home`; F-1, F-2)

Use small test files you made for this (`printf 'nestwork\n' > ~/f1.txt`); never a file you care
about. On `win2` the same checks are 22.22-22.25 and 22.27. 19.38-19.42 need **Require approval**
on at the receiving end (`nestwork files approval on`); 19.55-19.61 test it off (the default).

- [ ] **19.38 CLI send and accept.**
  Do: on `win2`, `nestwork.exe files approval on`. On `mac`, `nestwork send win2 ~/f1.txt`.
  Expect: ``Offered f1.txt (9 B) to win2: Nestwork there saves it in Downloads, or it waits there
  until someone accepts it (`nestwork files` shows progress).`` (one line),
  exit 0.
  On `win2`, `nestwork.exe files`: `Waiting for you:` with an `ID`, `FROM` = `mac`'s name,
  `9 B`, `f1.txt`, and the accept/reject hint line. `nestwork.exe files accept <id>`:
  `Saved file <id> to C:\Users\<you>\Downloads\f1.txt`; the file has the same bytes
  (`Get-FileHash` on `win2`, `shasum -a 256` on `mac`). `nestwork.exe files accept <id>` again:
  `no file with id <id> is waiting for you; …`, exit 1.
  Do: `nestwork send win2 ~/Desktop` (a folder), `nestwork send win2 ~/nope.txt` and
  `nestwork send win2 ~/f1.txt ~/nope.txt`. Expect: `… is not a regular file (folders and devices
  are not sent)`, then a not-found error, then `f1.txt` offered and
  `1 of 2 files were not sent`, exit 1. `nestwork send nobody ~/f1.txt`: a no-match error, exit 1.
- [ ] **19.39 Reject, offline queue, list.**
  Do: send `f1.txt` again; on `win2` `nestwork.exe files reject <id>`.
  Expect: `Rejected file <id>. Rayfish: declined f1.txt from <10 hex>`; the file is not in
  `win2`'s Downloads. Do: take `win2` off the mesh (`ray down` there), send from `mac`. Expect: `Queued f1.txt (9 B) for
  win2: Rayfish offers it when win2 comes online.`; `nestwork files` on `mac` lists it under
  `Queued until the machine is online:`. `ray up` on `win2`: once Rayfish delivers it, it appears
  under `win2`'s `Waiting for you:` and leaves `mac`'s queue.
  Auto-accept: on `win2`, `ray files auto-accept add <mac's endpoint id>`, then send again from `mac`. Expect: the same
  `Offered …` line on `mac`; nothing under `win2`'s `Waiting for you:`; Rayfish saves the file on
  `win2` by itself (its `Transfers:` row ends `done` with `File … was saved to …`). Then
  `ray files auto-accept remove <mac's endpoint id>`.
- [ ] **19.40 Send from the window.**
  Do: on `win2`, approval on (19.38). Open the Nestwork window on `Devices`, select `win2`.
  Expect: `SEND FILES` is a dashed drop zone with an upload icon and `Drop files here`, and no
  other text. Do: drag `f1.txt` from Finder over the window. Expect: the zone is highlighted. Drop
  it anywhere on `win2`'s details. Expect: it is sent at once (no button): a line `f1.txt` /
  `Sending…`, then `Waiting for win2 to accept` with **Cancel**; on `win2`, accept it: the line
  becomes `Sent` (within ~2 s) and **Cancel** goes away.
  Do: select `This Mac`, drop `f1.txt` on its details. Expect: nothing is sent; `SEND FILES` shows
  `1 file ready to send`, the name, a device choice with **Send** and **Clear**. Choose `win2`,
  **Send**: sent as above. Drop `f1.txt` directly on `win2`'s row in the list while `This Mac` is
  shown: `win2` becomes selected and the file is sent to it. Drop on the `This Mac` row: kept,
  nothing sent.
  Do: open the `Files` page, drop `f1.txt` there. Expect: the window switches to `Devices` and the
  shown device's `SEND FILES` holds `1 file ready to send` with **Send to <device>** and **Clear**;
  nothing is sent until you click. Same from `Add a device`.
  Do: drop a folder on `win2`. Expect: `Not sent: … is not a regular file (folders and devices are
  not sent)` in red. Drop 60 files on `This Mac`: `10 more files were dropped; Nestwork sends at
  most 50 at once.`; **Clear** drops them without sending. Lines break only between words (a long
  file name may break inside).
  Do: `ray down` on `win2`, drop `f1.txt` on `win2`. Expect: `Queued: win2 is offline` with
  **Cancel**; **Cancel**: `Canceled`, and `nestwork files` on `mac` no longer lists it under
  `Queued until the machine is online:`. `ray up` on `win2` afterwards.
  Do: drop a file of 500 MB or more on `win2` and click **Cancel** while it shows `Sending … of …`.
  Expect: `Canceled. win2 may still get it` (the file may still arrive on `win2`).
- [ ] **19.41 Receive with approval on: the window and the menu row.**
  Do: on `mac`, `nestwork files approval on` (or the window's **Require approval** switch on
  `Files`). On `win2`, `nestwork.exe send mac C:\Users\<you>\f1.txt`.
  Expect within ~5 s: the menu has `1 file waiting…` above `Add a device…`; choosing it opens the
  window on `Files` (sidebar `Files` with a `1` badge): **Require approval** on with `Files wait
  until you accept them.`, `Files are saved in /Users/<you>/Downloads.`, `WAITING FOR YOU` with
  `f1.txt`, `From <win2's name> · 9 B (as the sender says)`, **Accept**, **Reject**.
  Do: **Accept**. Expect: the row shows `Accepting…`, then `DONE HERE` with
  `Saved f1.txt to /Users/<you>/Downloads/f1.txt` (a second copy is saved as `f1 (1).txt`) and
  **Show Downloads folder**, which opens Finder on Downloads; the menu row goes away;
  `xattr -p com.apple.quarantine ~/Downloads/f1.txt` prints `0083;<hex time>;Nestwork;<UUID>`.
  A second file and **Reject**: `Rejected f1.txt; it was not fetched.`; the file is not in
  Downloads. The file is never opened by Nestwork (no app starts).
- [ ] **19.42 Progress and a slow accept.**
  Do: `mkfile 2g ~/big.bin` on `mac`; send it to `win2` (window or CLI); on `win2` accept it.
  Expect on both sides' `Files` page: `TRANSFERS` with `To win2 · … of 2.0 GiB · transferring`
  (`From mac · …` on `win2`) and a progress bar that grows (the window reads Rayfish's lists every
  second while open); `nestwork files` shows the same row under `Transfers:` (`WAY` `to`/`from`).
  If the accept takes over 30 s: `Rayfish took big.bin and is still receiving it into …; see
  Transfers.`, and the transfer ends with `Saved to …`. Delete `big.bin` on both after.
- [ ] **19.43 Peer text is cleaned.**
  Do: on `mac`, `printf x > ~/$'evil\e[31mred.txt'` and send it to `win2`.
  Expect: wherever `win2` shows the name (`nestwork.exe files`, the Files page, the Transfers
  rows on both sides) it reads `evil?[31mred.txt`, never coloured text. Delete the file after.

### Receive without approval (`mac` ← `win2`; F-2)

Require approval off on `mac` (`nestwork files approval off`; the default). The app's engine runs.

- [ ] **19.55 Saved as it arrives, marked.**
  Do: on `win2`, send `f1.txt` to `mac` (window or CLI).
  Expect within ~5 s on `mac`, with no click: `~/Downloads/f1.txt` with the same bytes; the menu
  shows `Received f1.txt` (it opens `Files`); `Files` lists it under `RECEIVED` with `From <win2's
  name>` and **Show in folder**, which selects the file in Finder and does not open it.
  `xattr -p com.apple.quarantine ~/Downloads/f1.txt`: `0083;<hex time>;Nestwork;<UUID>`. On
  `win2`, `Set-Content $HOME\f.command 'echo hi'` and send it; on `mac`,
  `chmod +x ~/Downloads/f.command` and double-click it: Gatekeeper asks first. `nestwork files` ends with
  `Require approval: off. The Nestwork engine saves files that devices on your networks send
  into /Users/<you>/Downloads as they arrive.` The engine log names the offer id, never the
  file's text. Delete the files after.
- [ ] **19.56 Two at once, a third is queued.**
  Do: on `win2`, make three 1 GiB files and send all three to `mac` in one drop.
  Expect on `mac`'s `Files`: two `From win2 · … · transferring` rows at a time; the third under
  `TRANSFERS` as `From win2 · 1.0 GiB · Queued` with **Cancel** (not under `WAITING FOR YOU`, no
  **Accept**/**Reject**, the `Files` badge and the menu show no waiting file); `nestwork files`
  lists it under `Queued (saved on its own when a receive ends):`. When one is done it is saved
  on its own, with no click. Do it again and click **Cancel** on the queued row: `Canceled <name>;
  it was not fetched.`, the row goes, nothing in Downloads. With **Require approval** on, the same
  drop waits under `WAITING FOR YOU` with **Accept**/**Reject** as before. Delete them on both
  after.
- [ ] **19.68 Cancel on the receiving device stops the file.**
  Do: on `win2`, make a 2 GiB file and send it to `mac` (approval off). On `mac`'s `Files`, click
  **Cancel** on its `From win2 · … · transferring` row while it moves.
  Expect: the row shows `Canceling…`, then reads `… · Canceled`; `DONE HERE` says `Canceled
  <name>; it was not saved.`; within ~5 s the file is not in `~/Downloads`, `nestwork files` on
  `mac` lists it neither under `Waiting for you` nor as moving, and it is not received again on
  its own (watch for a minute).
  Do: the same with `nestwork files cancel <id>` (the transfer id from `nestwork files`).
  Expect: `Canceled transfer <id> and rejected its file (offer <n>); it was not saved.`
  Do: a small file that is saved before you can click (or a transfer id that just ended).
  Expect: `<name>: It finished before Cancel reached it; it is saved.`; the file stays in
  Downloads.
  Do: cancel a 2 GiB receive as above, and right after the click send the same file again from
  `win2`. Expect: the first is canceled as above; the second waits under `WAITING FOR YOU` with
  `Like a file you canceled` (not saved on its own); **Accept** saves it by hand.
  Expect after each cancel: no `~/.nestwork/files-canceled.toml` is left once the file was
  rejected (a failed reject and the engine restart after it are covered by
  `crates/nest-core/tests/receive.rs`).
  Compare: **Cancel** on `win2` (the sender) while `mac` fetches: `Canceled. mac may still get
  it`, and the file still arrives on `mac`. Delete the files after.
- [ ] **19.57 Not enough free space.**
  Do: on `mac`, fill the disk until under ~3.5 GiB is free, send a 1 GiB file from `win2` (it
  needs twice its size plus 2 GiB: 4 GiB).
  Expect: it stays under `WAITING FOR YOU` with `Not enough free space` in red; **Accept** still
  works by hand. Free the space: it is saved on its own within ~3 s. Do: with ~25 GiB free, send
  two 10 GiB files from `win2` in one drop. Expect: the first is saved on its own, the second
  waits with `Not enough free space` while the first moves (it counts what the first may still
  write).
- [ ] **19.58 Require approval switch.**
  Do: on `Files`, turn **Require approval** on; send a file from `win2`.
  Expect: the switch moves at once; `nestwork files` says `Require approval: on. Files wait until
  you accept them.`; the file waits. Turn it off: the waiting file is saved within ~3 s. With the
  engine stopped (`launchctl bootout gui/$(id -u)/app.nestwork.Nestwork.engine`),
  `nestwork files approval on` says `(Saved; the Nestwork engine is not running, it applies when it
  starts.)` and `nestwork files` says `Require approval: on. The Nestwork engine is not running, so
  files wait until you accept them.`; the window's `Files` page says `Files wait until you accept
  them: the Nestwork engine does not answer.` Restart the engine; set it off again.
- [ ] **19.59 Settings file, standby, restart.**
  Do: `chmod 644 ~/.nestwork/files.toml`. Expect: `nestwork files` shows `Settings: …` with the
  reason and nothing is saved on its own (counts as on); `nestwork files approval off` writes a
  private file again. Do: write `not = [toml` into it (keeping 0600). Expect: `Settings: … is not
  valid TOML settings.`, files are saved on their own (counts as off), one warning in the engine
  log. Put Rayfish on standby (the switch off): a file sent from `win2` is queued there, nothing is
  accepted, the Files page says `Not saving files on their own now: Rayfish is on standby.`, and the
  engine log has no error line per check. Stop Rayfish: one `Rayfish does not answer` line, not
  one per check. Start it again; with approval on, send a file, quit the engine, set approval off
  with the file, start the engine: the waiting file is saved once.
- [ ] **19.60 Names that need your OK, and a flood.**
  Do: on `win2`, `Set-Content $HOME\a.url '[InternetShortcut]'` and send `a.url`, then a file whose
  name has a right-to-left mark (`Set-Content ("$HOME\inv" + [char]0x202E + "fdp.exe") x`).
  Expect on `mac`: both stay under `WAITING FOR YOU` with `Needs your OK` in red, nothing in
  Downloads; **Accept** saves them by hand. Do: on `win2`, make 101 empty files
  (`1..101 | % { New-Item "$HOME\e\$_.txt" -Force }`) and send them in one drop. Expect: 100 are
  saved on their own; the last waits with `Too many files from <win2's name> this hour`.
  Delete the files after.
- [ ] **19.61 A slow receive is still marked.**
  Do: on `win2`, make a 3 GiB file and send it to `mac` over a slow link (so it takes over 30 s);
  separately, `nestwork files approval on`, send it again and on `mac` run
  `nestwork files accept <id> --into ~/picked`.
  Expect: both end with `xattr -p com.apple.quarantine` set on the saved file (`~/Downloads/…`
  and `~/picked/…`) within ~3 s of `nestwork files` listing the transfer `done`; the second
  accept prints `Rayfish took file <id> and is still receiving it into /Users/<you>/picked; …`.
  With the engine stopped, the same accept adds `It is not marked as downloaded when it arrives:
  the Nestwork engine does not answer.` Set approval off again; delete the files after.

### Dock (`mac`; M-R3)

Use the bundle from `scripts/bundle-app.sh` in `/Applications` (a Dock icon needs the `.app`).

- [ ] **19.44 Dock icon while a window is open.**
  Do: quit Nestwork, then open `/Applications/Nestwork.app` from Finder.
  Expect: the Nestwork window opens; a Nestwork Dock icon (the app's icon) and a `Nestwork` entry
  in Cmd-Tab; the menu bar shows the app menu `Nestwork`, `Edit`, `Window`. With a join request
  waiting (19.25), open the Approvals window too (`1 waiting for approval…`), then close the
  Nestwork window: the Dock icon stays. Close the Approvals window: the Dock icon and the
  Cmd-Tab entry go; the menu bar icon
  stays; the app still runs (`pgrep -x Nestwork`). Menu **Open Nestwork…**: the Dock icon is back.
- [ ] **19.45 Keep in Dock, pinned click.**
  Do: with the window open, right-click the Dock icon → Options → **Keep in Dock**; close the
  window. Expect: the pinned icon stays (no running dot). Do: click it. Expect: the Nestwork window
  opens in front. Close it; open Nestwork from Spotlight, then from Launchpad, then from Finder.
  Expect: each time the window opens in front; still one menu bar icon. Quit Nestwork from the
  menu, click the pinned icon: the app starts with its window.
- [ ] **19.46 Login start opens nothing.**
  Do: turn on `Open at login` (19.8), log out and in.
  Expect: the menu bar icon only: no window, no Dock icon (also with Nestwork kept in the Dock).
  Then, with an `app.nestwork.Nestwork.app.plist` written by Nestwork 0.2.3 (no `--autostart` in
  `ProgramArguments`; put one back with an editor and `plutil -lint`), log out and in.
  Expect: still no window; after the login the plist ends with `--autostart` again.
  Then, with macOS's **Reopen windows when logging back in** ticked and the Nestwork window open,
  log out and in. Note whether the window opens (macOS may restart the app as a start by hand).
- [ ] **19.47 App menu.**
  Do: with the window open, Nestwork menu → **About Nestwork**. Expect: a panel with `Nestwork` and
  the version. **Hide Nestwork** (Cmd-H) hides the window; clicking the Dock icon shows it.
  In the window's search box type a name, Cmd-A, Cmd-C, Cmd-V into TextEdit: the same text; then
  copy text in TextEdit and Cmd-V into the search box: it is pasted. Cmd-W closes the window.
- [ ] **19.48 Quit from the Dock and Cmd-Q.**
  Do: with the window open, press Cmd-Q. Expect: the app quits (menu bar icon and Dock icon go);
  `launchctl print gui/$(id -u)/app.nestwork.Nestwork.engine | grep state` still says
  `state = running`. Open the app again, right-click its Dock icon → **Quit**: the same.
  Closing the last window with the red button does not quit (the menu bar icon stays).

### Device OS (`mac` ↔ `win2`, both on `home`; M-R5, M-R6)

The OS comes from each device's Nestwork engine, on its mesh addresses, TCP port 47318
(README "Each device's operating system"). Each engine adds the Rayfish rule
`in allow tcp 47318 any <network>` for each network it is on (docs/lan-access.md §4, "The system
info port rule"). Both run this build's engine, both users are Rayfish operators, and `win2` has
the `Nestwork-Mesh-In` rule. `home` is closed on both (`nestwork close home`).

- [ ] **19.49 Mac sees the PC's OS on a closed network.**
  Do: make sure `win2` shows `Connected` in `mac`'s window (Ping it once if it is `Not checked`),
  wait up to a minute.
  Expect: `ray firewall show` on each machine lists `in allow tcp 47318 any home` once, and
  `nestwork status` there has `System info port (TCP 47318): open to "home".`; the ACCESS column
  still says `closed`. In `mac`'s window, `win2`'s list row shows the four-pane Windows icon
  before its name (hover: `Windows`) and only `<its .ray name or address>` under the name, no
  `Windows ·` word; its details header shows the same icon and `System: Windows` under the state.
  `This Mac` shows the apple icon and `System: macOS`. In `win2`'s window: `mac` shows the apple,
  `This PC` shows the Windows icon. A screen reader reads the icon as `macOS` / `Windows`.
  `nestwork services` on either machine does not list port 47318.
- [ ] **19.50 Rule removed by hand: back once, then left out.**
  Do: on `win2`, `ray firewall show`, then `ray firewall remove <index>` for the
  `in allow tcp 47318 any home` rule. Expect: within a minute, `ray firewall show` lists it again.
  Do: remove it again. Expect: it stays gone (check after 3 minutes); `win2`'s engine log has one
  line saying the rule was removed again and is left out until the engine restarts; `mac`'s window
  shows `win2` with the plain computer icon and no `System:` line within 5 minutes once `mac`'s
  engine restarted or `win2` reconnected. Restart `win2`'s app (Quit, start it). Expect: the rule
  is back within a minute and `win2` shows the Windows icon in `mac`'s window within 5 minutes.
- [ ] **19.51 Plain computer on standby, rule untouched.**
  Do: on `mac`, `ray down`; reopen the window. Expect: every device shows the plain computer icon
  (only `This Mac` keeps the apple); `ray firewall show` is unchanged. `ray up`: once `win2` is
  `Connected` again, its Windows icon comes back within a minute or so.
  Do: `ray down` on `win2`. Expect: once `mac` shows `win2` `Not connected`, its icon becomes the
  plain computer; back after `ray up` there and a reconnect (within a minute or so).
- [ ] **19.52 Plain computer without Nestwork, without operator rights, or with the port blocked.**
  Do: a device on `home` that runs Rayfish but no Nestwork engine (or an older one). Expect: it
  shows the plain computer icon (hover: `Unknown system`) and no `System:` line, also when
  `Connected`, also when its name contains `mac` or `windows`.
  Do: on `mac`, remove the rule (`ray firewall remove <index>`) and the operator
  (make another user the operator: `sudo ray set-operator <another user>`), restart the engine
  (`launchctl kickstart -k gui/$(id -u)/app.nestwork.Nestwork.engine`). Expect: the engine log
  (`~/Library/Logs/Nestwork/engine.log`) has one line saying Rayfish refused the rule (no network
  name), and no more such lines over the next 5 minutes; no rule appears; `win2`'s window shows the
  plain computer for `mac`. Give the operator back (`sudo ray set-operator $USER`); restart the
  engine. Expect: the rule is there within a minute.
  Do: on `mac`, `ray firewall add in deny --protocol tcp --port 47318 --network home`. Expect: the
  engine adds no allow rule for `home` (the deny stays, check after 2 minutes; one log line); remove
  the deny afterwards.
  Expect the plain computer for `win2` too while its Windows Firewall blocks the port (the
  `Nestwork-Mesh-In` rule removed, docs/lan-access.md §6), and within 5 minutes of the rule being
  added back, the Windows icon again.
- [ ] **19.53 The rule is not a share.**
  Do: on `mac`, `nestwork share 47318`, `nestwork unshare 47318`, `nestwork unshare 47318 --network
  home`. Expect: each says `port 47318 is Nestwork's own: …`, exit 2, and `ray firewall show` is
  unchanged. Do: `nestwork open home`, then `nestwork close home`. Expect: `close` removes only the
  open rule, says `Machines on "home" can now reach only Nestwork's system answer (TCP 47318) here
  (and pings, if allowed).` (with mesh SSH on: `… only mesh SSH and Nestwork's system answer
  (TCP 47318) …`) and a line `Rule <n> lets in TCP 47318 (Nestwork's system answer: …)`, exits 0,
  and the 47318 rule is still in `ray firewall show`. Do: on `mac`,
  `ray firewall add in deny --protocol tcp --port 47318 --network home` after removing the 47318
  rule. Expect: `nestwork status` says `System info port (TCP 47318): a deny rule closes it on
  "home".`; remove the deny afterwards.
- [ ] **19.54 A network joined while the engine runs.**
  Do: on `mac`, join a second network `lab` (invite from another of its machines). Expect: within a
  minute `ray firewall show` lists `in allow tcp 47318 any lab`, and `nestwork status` names both
  networks after `open to`. Leave `lab` (`ray leave lab`). Expect: the `lab` rule stays in
  `ray firewall show` (Rayfish keeps a network's rules) and `nestwork status` no longer names `lab`.
  Remove it with `ray firewall remove <index>`.

### Device name (`mac`, coordinator of `home`, member of `work`; R-1)

`mac` is on `home` (with `linux`) and `work`; its user is a Rayfish operator. Note its name
first (`nestwork status`); 19.67 gives it back.

- [ ] **19.62 A new device takes its own name.**
  Do: on `mac`, `Add a device`, network `home`. Expect: the empty name field shows the grey text
  `Its device name`; the label still reads `Name for the new device (optional)`. Do: create an
  invite without a name and join with it from a computer named `Spare-Box` (System Settings >
  General > About > Name on a Mac; Settings > System > About > Rename this PC on Windows).
  Expect: it shows up as `spare-box` (`spare-box.home.ray`) on `mac`. From a phone, or a computer
  whose name `home` already has: a random word instead (Rayfish's rule).
- [ ] **19.63 Rename in the window.**
  Do: open the Nestwork window, select `This Mac`. Expect: **Copy name** and **Rename** (a pencil
  icon); no **Rename** on `linux` or any other device. Do: **Rename**. Expect: the name becomes a
  text field with the whole name selected and focused; **Save** and **Cancel** replace the
  buttons. Do: type `Studio Mac`. Expect: `Saved as studio-mac` under the field. Do: press Enter.
  Expect: within a second the header and the list row say `studio-mac`, the row's address
  `studio-mac.home.ray`, `Renamed to studio-mac.` under the buttons (gone after a few seconds),
  focus back on **Rename**; `ray status` shows `studio-mac` on both networks, and `linux` shows
  `studio-mac` within a minute (`ping6 studio-mac.home.ray` answers; the old name no longer
  resolves). In dark mode (System Settings > Appearance > Dark) the field, its text and the line
  under it are readable.
- [ ] **19.64 Cancel, Esc, nothing usable, the same name.**
  Do: **Rename**, type `other`, press Esc. Expect: the field closes, the name is unchanged,
  focus is on **Rename**, nothing was sent (`ray status` unchanged). Same with **Cancel**.
  Do: **Rename**, type `!!!`. Expect: `Use letters a-z or digits.` in red and **Save** greyed;
  Enter does nothing. Do: type `Localhost`. Expect: `localhost cannot be used. Pick another name.`
  in red and **Save** greyed (also for `unknown` and `android`). Do: empty the field. Expect:
  **Save** greyed, no line. Do: type the current name and Save. Expect: `This Mac is already named
  studio-mac.`
- [ ] **19.65 A name another device has.**
  Do: rename `mac` to `linux` (the name of the other device on `home`). Expect: on `home`
  (coordinated here) the name is `linux-1` at once: `Renamed to linux. On “home” it is linux-1:
  another device there is named linux.`; on `work` it is `linux` unless its coordinator corrects
  it, which the window then shows within a minute. (If `linux` is also on `work`: while `work`
  lists `linux` twice, `This Mac` shows no `.ray` name there and no **Copy name** for `work`.)
  Not a manual step: a network that refuses the name, one Rayfish is still starting after a
  restart, and Rayfish not answering in time cannot be brought about on purpose on a real machine
  (Rayfish runs as root and saves its config itself). The automated tests cover them against the
  fake Rayfish: `one_network_refusing_is_a_partial_rename`,
  `a_network_rayfish_is_still_starting_keeps_its_name`,
  `only_networks_still_starting_is_not_no_network` and `a_timeout_stops_the_rename`
  (`crates/nest-core/tests/ray_rename.rs`); `one_network_refusing_exits_1_and_says_which` and
  `a_network_rayfish_is_still_starting_exits_1_and_says_so` (`crates/nest-cli/tests/rename_cmds.rs`);
  `run_partial_failure_says_which_network_kept_its_name`,
  `run_names_a_network_rayfish_is_still_starting`, `result_line_is_short_and_names_what_kept_the_old_name`
  (`crates/nest-ui/src/view/main_window/rename/tests.rs`) and `a_name_not_confirmed_shows_no_ray_name`
  (`crates/nest-ui/src/view/main_window/tests.rs`).
- [ ] **19.66 Without operator rights, or with Rayfish stopped.**
  Do: make another user the operator (`sudo ray set-operator <another user>`), then Rename and
  Save. Expect: the field stays open with `The name was not changed: Rayfish refused the request:
  permission denied. This user is not a Rayfish operator. Run `sudo ray set-operator $USER` …`
  in red; the name is unchanged. Give the operator back. Do: `sudo ray stop`, Rename, Save.
  Expect: `The name was not changed: Rayfish is not running …`; `sudo ray start` afterwards.
- [ ] **19.67 `nestwork rename`.**
  Do: `nestwork rename "Studio Mac"`. Expect: `Name: studio-mac (from "Studio Mac")`, then one
  line per network: `home: <old> -> studio-mac`, `work: <old> -> studio-mac`; exit 0. Run it
  again: `home: studio-mac (unchanged)`, … (nothing sent). `nestwork rename lab-box --network
  work`: only `work: studio-mac -> lab-box`. `nestwork rename '!!!'`: exit 2,
  `"!!!" has no letters a-z or digits, so it cannot be a name; nothing was changed`.
  `nestwork rename android`: exit 2, `"android" cannot be a name: Rayfish keeps it for devices
  that have none; nothing was changed`.
  `nestwork rename --help` explains the rule. Give `mac` its old name back
  (`nestwork rename <old name>`).

### More coordinators (`mac`, coordinator of `home`, member of `work`; C-1)

A grant cannot be undone: use a throwaway network. On `mac`: `ray create --name c1test` (it
coordinates `c1test`). Join it from `win2` and from a phone. The phone runs Rayfish's Android app
(`xyz.rayfish.android`, menu **Invite to share**): Nestwork's Android app has no invite screen
yet, so it can take the key but not show it. Only one VPN runs on a phone at a time, so
disconnect Nestwork's first. `mac`'s user is a Rayfish operator. `ray nuke c1test --force` on
every device afterwards (19.75). Note each device's short id (`nestwork peers`).

- [ ] **19.69 Only where this machine coordinates.**
  Do: open the Nestwork window, select a device on `work` only (where `mac` is a member). Expect:
  no **Make coordinator**. Select `This Mac`: `Coordinator` next to its name in the list and in
  the header; no **Make coordinator**. `nestwork coordinator add work <that device>`: exit 1,
  `this machine does not coordinate "work", so it cannot make another device a coordinator there;
  run this on a coordinator of "work"`; nothing sent (`ray admin work list` unchanged on its
  coordinator).
- [ ] **19.70 The confirm dialog.**
  Do: select `win2` (online). Expect: **Make coordinator** with a key icon (`Make coordinator of
  c1test` when `win2` shares more than one network that `mac` coordinates). Click it. Expect: a
  dialog `Make coordinator?`, `win2 (<win2's short id>) will be able to add and remove devices on
  c1test. This cannot be undone.` (its name on `c1test`: when `c1test` calls it `win2-1`, the
  dialog says `win2-1`), focus on **Cancel**. Press Enter. Expect: the dialog closes, focus on
  the action, nothing sent. Open it again and press Esc, then again and click **Cancel**: the
  same. In dark mode the dialog, its text and both buttons are readable and the page behind it is
  dimmed. Tab moves between the two buttons only.
- [ ] **19.71 Grant to an online device.**
  Do: open the dialog, Tab to **Make coordinator**, press Enter (or click it). Expect: the button
  greys while it runs, then `win2 (<short id>) is now a coordinator of c1test.` under the buttons
  and, within seconds, `Coordinator` on `win2`'s row and page; **Make coordinator** is gone for
  it. On `win2`: `nestwork coordinator list c1test` lists `mac` as `coordinator` and `win2` as
  `coordinator (this machine)`.
- [ ] **19.72 Grant to an offline phone, then cancel.**
  Do: turn the phone's Rayfish off (or airplane mode); on `mac` select the phone, **Make
  coordinator**, confirm. Expect: `Waiting for <phone> (<short id>) to come online (keep this Mac
  on)` with **Cancel**. `nestwork coordinator list c1test` shows it `waiting until it is online`.
  Click **Cancel**. Expect: the line goes, `Canceled: <phone> (<short id>) will not get the key of
  c1test.`; the list no longer shows it. Turn the phone on: it does not get the key (no
  `Coordinator` after a minute).
- [ ] **19.73 Phone takes the key, the Mac is turned off, the phone invites.**
  Do: with the phone offline, grant again (19.72) and leave `mac` on; then turn the phone on and
  open Rayfish there. Expect: within a minute of the phone being online and active, `Coordinator`
  on the phone's row on `mac`, the waiting line gone. (With `mac` off when the phone comes online,
  nothing arrives: the grant waits in `mac`'s Rayfish; it arrives once both are on.) Turn `mac`
  off. On the phone: network `c1test` > **Invite to share**. Expect: a code; a fourth device joins
  `c1test` with it, and `win2` lists it. Then on `win2` (also a coordinator, 19.71): `Add a
  device`, network `c1test`, make an invite; another device joins with it while `mac` is still
  off.
- [ ] **19.74 Refused before any request; rights; Rayfish stopped.**
  `nestwork coordinator add c1test nosuchdevice` and `nestwork coordinator add c1test <a device
  only on work>`: each exit 1 with a reason (`no machine named …`, `… is not on network
  "c1test"`); `nestwork coordinator add c1test <this machine's name>`: exit 2, `… is this machine;
  it coordinates "c1test" already`; `ray admin c1test list` unchanged. `nestwork coordinator add
  c1test win2` again: `"win2" (<short id>) is a coordinator of "c1test" already; nothing
  changed.` Make another user the operator: **Make coordinator** on a device shows `… This user is
  not a Rayfish operator. Run `sudo ray set-operator $USER` …` in red, and `nestwork coordinator
  add` says the same (exit 1); `nestwork coordinator list` still lists the coordinators, then
  `"c1test": the grants waiting for their device could not be read: …` (exit 1); give it back.
  `sudo ray stop`: the CLI exits 3 with `Rayfish is not running …`; `sudo ray start`.
- [ ] **19.75 Clean up.** `ray nuke c1test --force` on every device that joined it (a coordinator
  cannot be removed by another one).

## 20. Open networks (LAN access)

Checks for [lan-access.md](lan-access.md). Machines: `mac`, `linux` and `win` (Windows 11, with
the Rayfish service, and two accounts: one administrator, one standard user). All three run this
build of `nestwork` and are Rayfish operators. Network: `home`. A second network: `lab`.

On `win`, build with `cargo build --release -p nest-cli` and put `target\release` on `PATH`. Run
`nestwork` in PowerShell or Windows Terminal. Exit status on Windows: `$LASTEXITCODE`.

Each machine's mesh address: run `nestwork status` on that machine and read the ADDRESS column of
`home`. Each machine's name: NAME in `nestwork peers`.

- [ ] **20.1 Join opens.**
  Setup: `win` is not on `home` (else run `nestwork close home`, then `ray leave home` there
  first: Rayfish keeps the open rule after a leave, and the join would then print
  `Already open …` without the warning). On `mac`:
  `nestwork invite create home --expires 30m`.
  Do on `win`: `nestwork join`, paste the code.
  Expect: `Joined "home". …`, then `Opened "home" to its machines (Rayfish: …).`, then the warning
  from lan-access.md §3, with the Windows line
  `Windows file sharing and Remote Desktop, if they are turned on, are reachable too (they ask for a password unless that was turned off).`
  Exit 0. `nestwork status` on `win`: ACCESS of `home` is `open`.
- [ ] **20.2 Windows Firewall hint appears.**
  Setup on `win`: Windows Firewall is on for public networks. The `Nestwork-Mesh-In` rule is not
  there (if it is, run the removal script from lan-access.md §6 in PowerShell opened as
  Administrator).
  Do on `win` (administrator account, normal PowerShell, not elevated): `nestwork status`.
  Expect: under the table, `Windows Firewall may block your machines: …`, then
  `To add the rule, run this once in PowerShell opened as Administrator:` and the script, the same
  as in lan-access.md §6, indented by four spaces.
- [ ] **20.3 The script adds the rule, and the hint goes away.**
  Do: copy the script from the output of 20.2. Paste it into PowerShell opened as Administrator.
  Expect: no error.
  Do: in that PowerShell, `Get-NetFirewallRule -Name 'Nestwork-Mesh-In' | Format-List Name,Group,Enabled,Direction,Action`
  Expect: Group is `Nestwork`, Enabled is `True`, Direction is `Inbound`, Action is `Allow`.
  Do: paste the script a second time.
  Expect: no error; `Get-NetFirewallRule -Name 'Nestwork-Mesh-In'` still shows one rule.
  Do (normal PowerShell): `nestwork status`.
  Expect: no `Windows Firewall may block` lines.
- [ ] **20.4 Standard account gets a correct answer.**
  Do: sign in to `win` with the standard (non-admin) account. Run `nestwork status` with the rule
  there (after 20.3). Then, as Administrator, remove the rule (lan-access.md §6). Run
  `nestwork status` again as the standard user.
  Expect: with the rule, no hint. Without the rule, the hint of 20.2. If the hint does not show
  without the rule, the check could not tell: write it down in section 21. Optional, from this
  repo: `cargo test -p nest-cli real_host_firewall_check -- --ignored --nocapture` prints what the
  check found (expect `rule: Missing, public_on: Some(true)` without the rule). Add the rule
  again (20.3) before 20.5.
- [ ] **20.5 Mac to Windows.**
  Setup on `win`: `python -m http.server 8000 --bind ::` in a second terminal. If Windows asks
  whether Python may use networks, write down that it asked and what you chose.
  Do on `mac`: `curl -g --max-time 10 'http://[<win mesh address>]:8000/'`, then
  `curl --max-time 10 http://<win name>.home.ray:8000/`.
  Expect: both print a directory listing (HTML). Stop the server with Ctrl-C.
- [ ] **20.6 Windows: IPv4-only services are passed on by the engine (NW-60).**
  Setup on `win`: `home` is open (20.1); the Nestwork app runs (or `nestwork daemon` in a second
  terminal). `python -m http.server 8001 --bind 0.0.0.0` in another terminal. If Windows asks
  whether Python or Nestwork may use networks, write down that it asked and what you chose
  (choose **Allow** for both; if a block rule for Python covers the Private profile, 8001 reads
  `no (Windows Firewall blocks this program)`, see 20.6d).
  Do on `win`, after up to 30 s (up to 90 s right after the engine starts):
  `nestwork services`.
  Expect: MESH `yes (bridged by Nestwork)` for 8001, and no IPv4 line under the table. The
  engine's log (`%LOCALAPPDATA%\Nestwork\Logs\engine.log`, or the `nestwork daemon` terminal)
  has one line `ipv4 bridge: port passed on to the mesh` with `port=8001`, and no address of
  `mac`.
  Do on `mac`: `curl -g --max-time 10 'http://[<win mesh address>]:8001/'`, then
  `curl --max-time 10 http://<win name>.home.ray:8001/`.
  Expect: both print a directory listing. The server's log on `win` shows the client as `win`'s
  own IPv4 LAN address, not `127.0.0.1` and not a mesh address.
- [ ] **20.6a Loopback-only stays private.**
  Do on `win`: stop the server; `python -m http.server 8002 --bind 127.0.0.1`.
  Expect: `nestwork services` shows MESH `no (loopback only)` for 8002. On `mac`,
  `curl -g --max-time 10 'http://[<win mesh address>]:8002/'` gets no answer. Stop the server.
- [ ] **20.6b Closed network, setting off, `::`.**
  Do on `win`: `python -m http.server 8001 --bind 0.0.0.0` again, check 20.6's `curl` works, then
  `nestwork close home` and wait 30 s.
  Expect: the `curl` on `mac` gets no answer; `nestwork services` shows `no (IPv4 only)` for 8001
  and a line that says no network is open; the log has `ipv4 bridge: port no longer passed on`
  with `port=8001`. Then `nestwork open home`: within 30 s the `curl` works again.
  Do: add `[services]` and `ipv4_bridge = false` to `%USERPROFILE%\.nestwork\config.toml`; wait
  30 s.
  Expect: the `curl` gets no answer; `nestwork services` says `ipv4_bridge` is `false`. Remove the
  lines; within 30 s the `curl` works again.
  Do: stop the server; wait 30 s; `python -m http.server 8001 --bind ::`.
  Expect: the `curl` on `mac` works; `nestwork services` shows `yes (open to "home")` for 8001
  (the program reaches the mesh itself; the engine stops passing the port on). Stop the server.
- [ ] **20.6c High port.**
  Do on `win`: `python -m http.server 40000 --bind 0.0.0.0`.
  Expect: `nestwork services` shows `no (IPv4 only)` for 40000 and the line
  `Nestwork does not pass programs that listen on IPv4 only (0.0.0.0) on to your machines on ports from 32768 up. …`.
  The `curl` on `mac` to port 40000 gets no answer. Stop the server.
- [ ] **20.6d Windows Firewall blocks the program.**
  Setup on `win`: `python -m http.server 8001 --bind 0.0.0.0`; 20.6's `curl` works.
  Do: as Administrator, open `wf.msc`, Inbound Rules, New Rule: Program, the path `where python`
  prints, Block the connection, Private only, name it `nw60 test`. Wait 90 s.
  Expect: `nestwork services` shows `no (Windows Firewall blocks this program)` for 8001 and a line
  that says to remove the rule in `wf.msc`; the `curl` on `mac` gets no answer; the engine's log
  has `Windows Firewall blocks this port's program` with `port=8001`. Then disable the rule (or
  delete it): within 90 s the `curl` works again. Repeat with the rule for Public only.
  Expect: the `curl` keeps working (the mesh is treated like a Private network). Delete the rule
  and stop the server.
- [ ] **20.7 Windows to Mac.**
  Setup on `mac`: `python3 -m http.server 8000 --bind ::` in a second terminal. If the macOS
  firewall is on and macOS asks, choose **Allow**.
  Do on `win`: `curl.exe -g --max-time 10 "http://[<mac mesh address>]:8000/"`, then
  `curl.exe --max-time 10 http://<mac name>.home.ray:8000/`.
  Expect: both print a directory listing. Stop the server with Ctrl-C.
- [ ] **20.8 Linux with ufw on.**
  Setup on `linux`, at the machine itself (`sudo ufw enable` can cut an SSH session): `home` is
  open there (`nestwork open home`). `sudo ufw status` says `inactive`; `nestwork status` shows no
  ufw lines. Then `sudo ufw enable`, and check that `systemctl is-active ufw` says `active`. Start
  `python3 -m http.server 8000 --bind ::` in a second terminal.
  Do on `linux`: `nestwork status`.
  Expect: `The ufw service is active on this computer and may block your machines (Nestwork can't read firewall rules without root).`,
  `To let them in, run:` and `    sudo ufw allow in on rayfish0` (or the interface name
  `ip -6 addr` shows for the mesh address).
  Do on `mac`: `curl -g --max-time 10 'http://[<linux mesh address>]:8000/'`
  Expect: no answer (time-out).
  Do on `linux`: the `sudo ufw allow in on …` line from the hint. Then the `curl` on `mac` again.
  Expect: a directory listing. `nestwork status` on `linux` still shows the ufw lines (Nestwork
  cannot read ufw's rules, so it says "may block" while ufw is active).
  Clean up: `sudo ufw delete allow in on <interface>`; `sudo ufw disable` if it was off before.
- [ ] **20.9 `close` closes.**
  Setup: `win` and `mac` share only `home`. The server of 20.5 runs on `win` again.
  Do on `win`: `nestwork close home; $LASTEXITCODE`
  Expect: `Closed "home": removed the open rule (it was rule <n>).`, then
  `Machines on "home" can no longer reach any service here (pings may still get through).` (or,
  with mesh SSH on, `… can now reach only mesh SSH here …` and a mesh SSH line; with the Nestwork
  engine's 47318 rule, `… Nestwork's system answer (TCP 47318) …` and a line for that rule);
  exit 0.
  `nestwork status`: ACCESS `closed`, and the `Closed: "home".` note. `nestwork services`: port
  8000 shows MESH `not shared`. On `mac`, the `curl` of 20.5 gets no answer.
  Do: `nestwork close home` again.
  Expect: `"home" was not open; nothing was removed.`, exit 0.
  Do: `nestwork open home`, then `nestwork open home` again.
  Expect: first `Opened "home" to its machines (Rayfish: …).` and the warning; the `curl` of 20.5
  works again; `nestwork services` shows MESH `yes (open to "home")` for 8000. Second:
  `Already open to every machine on "home" (rule <n>); nothing changed.`
- [ ] **20.10 A network joined with `ray join` stays closed.**
  Setup: `nestwork status` on `linux` shows no left-over rule for `lab` (else run
  `nestwork close lab` there first). On `mac`: `ray create --name lab`, then
  `ray invite lab create --expires 1h`.
  Do on `linux`: `ray join <invite-code> --name lab`, then `nestwork status`.
  Expect: `lab` has ACCESS `closed`, `home` still `open`. Under the table, a note starts with
  `Closed: "lab".` and ends with the command `nestwork open <network>`. `ray firewall show` has no
  rule for `lab`.
  Do on `linux`: `nestwork open lab`.
  Expect: `Opened "lab" to its machines (Rayfish: …).` and the warning; ACCESS of `lab` is `open`.
- [ ] **20.11 Left-over rule after `ray leave`.**
  Do on `linux` (after 20.10, `lab` open): `ray leave lab`, then `nestwork status`.
  Expect: a note that starts with `Left-over open rule for "lab", a network this machine is not on.`
  and ends with the command `nestwork close <network>`.
  Do: `nestwork close lab`.
  Expect: `Closed "lab": removed the open rule (it was rule <n>).`; `nestwork status` shows no
  left-over note. Clean up on `mac`: `ray leave lab` (or keep it for later tests).
- [ ] **20.12 Upgrade opens nothing.**
  Setup: a machine on a network joined with v0.1.0 (ACCESS was not shown then).
  Do: install this build, then `nestwork status`.
  Expect: that network is `closed` until you run `nestwork open <network>`.

## 21. Results

| Date | Machines + modes | Section | Result | Notes / exact messages |
|---|---|---|---|---|
| | | | | |

## 22. Windows tray app

What only a person can check: the real notification-area icon and menu, sign-in, Task Manager
and WebView2. Texts in backticks are exactly what the code shows (`…` stands for a value).
Machine: `win` (Windows 11, the Rayfish service set up, your account its operator, on `home`
with `mac` or `linux`). Windows 10 too if you have one.

Setup on `win`, in PowerShell from this repo:

1. Build: `cargo build --release -p nest-cli -p nest-app` (by package, as in section 0).
   The app is `target\release\nestwork-app.exe`, the CLI `target\release\nestwork.exe`.
2. Stop any terminal `nestwork daemon` (Ctrl-C), so the app's own engine is the engine.
3. `$app = (Resolve-Path target\release\nestwork-app.exe).Path`, then `& $app`.

- [ ] **22.1 Icon, one copy.**
  Expect: an icon in the notification area (a white three-dot mesh on a teal square; it may sit
  under the `^` overflow arrow), the Nestwork window (M-R3: a start by hand opens it), no console
  window. Close the window. Run `& $app` again: the running app opens its window (within a
  second); still one icon, and the second `nestwork-app.exe` is gone from Task Manager.
  `& $app --autostart` while it runs: nothing opens.
  Hover: tooltip `Nestwork — connected` (or `Nestwork` for the first second).
- [ ] **22.2 The app starts the engine.**
  Expect within ~5 s: `target\release\nestwork.exe engine status` says `Engine:       running`.
  Task Manager → Details, add the column "Command line": two `nestwork-app.exe`, one of them
  with `--engine`. `Get-Content $env:LOCALAPPDATA\Nestwork\Logs\engine.log` ends with
  `Nestwork engine running (fingerprint nest:…, control \\.\pipe\nestwork-…)`.
- [ ] **22.3 Menu (take a screenshot for the plan).**
  Do: left click the icon (then right click: the same menu).
  Expect, top to bottom: `✓ Nestwork — Connected` (a check mark, no switch: Windows menus have
  none); a line; `This PC: <host>.home.ray`; a line; `Devices on home` and the devices with a
  colored dot, each `<name> — <name>.home.ray — Connected` (or `Not connected`, `Checking…`,
  `Not checked`, as 19.4 and 19.4a); a line; `Add a device…`; a line; `Open Nestwork…`;
  `Open at login`; `Nestwork <version> · Rayfish 0.5.21`; `Quit Nestwork`. In a network with more
  than three devices, `All devices (N)` ends with a line and `Open Nestwork…`. No `This Mac`
  anywhere.
- [ ] **22.4 Connect switch row.**
  Do: click `Nestwork — Connected`.
  Expect: `Nestwork — Disconnecting…` (greyed), then `Nestwork — Disconnected` without the check
  mark and `Standby: mesh traffic off; peers still see this PC`; tooltip
  `Nestwork — standby (mesh traffic off; peers still see this PC)`. Click it again: back to
  `✓ Nestwork — Connected`.
- [ ] **22.5 Copy.**
  Do: `This PC: …` → `Copy name`; paste into Notepad. Expect exactly `<host>.home.ray`.
  `Copy IPv6 address`: exactly the address `nestwork status` shows.
- [ ] **22.6 Idle devices are checked when the menu opens.** As 19.4a, opening the menu with a
  click on the icon.
- [ ] **22.7 A killed engine is started again.**
  Do: Task Manager → Details → the `nestwork-app.exe` with `--engine` → End task. Open the menu.
  Expect: `Nestwork engine does not answer` and `Restart engine` for a few seconds at most, then
  they go away by themselves (write down how long; it must be under 60 s, normally under 10 s);
  tooltip ends in `; engine not answering` meanwhile. `engine.log` has a new
  `Nestwork engine running …` line.
- [ ] **22.8 Restart engine.**
  Do: end the engine as in 22.7 and at once click `Restart engine`.
  Expect: `Restarting engine…` (greyed), then the rows go away. Write down any
  `Could not restart the engine: …` line.
- [ ] **22.9 Quit leaves the engine running.**
  Do: `Quit Nestwork`.
  Expect: the icon goes; `nestwork.exe engine status` still says `running`. Start `& $app`
  again: Task Manager still shows one `nestwork-app.exe --engine` (the app found it running).
  Also close the PowerShell window that started the app: the engine keeps running.
- [ ] **22.10 Open at login.**
  Do: click `Open at login`.
  Expect: it gets a check mark; `reg query HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v Nestwork`
  shows `"<full path>\nestwork-app.exe" --autostart`; Task Manager → Startup apps lists it.
  Sign out and in: the icon comes back and the engine runs. Click `Open at login` again: the
  check mark goes and `reg query` finds no `Nestwork` value.
- [ ] **22.11 Moved app repaired at start.**
  Do: turn `Open at login` on, `Quit Nestwork`, copy `nestwork-app.exe` to another folder (for
  example `$env:TEMP\nw\`) and start that copy.
  Expect: `reg query …\Run /v Nestwork` now names the copy. Turn `Open at login` off before
  deleting the copy.
- [ ] **22.11a App log.**
  Do: `Get-Content $env:LOCALAPPDATA\Nestwork\Logs\app.log`.
  Expect: a line `Nestwork: Open at login now starts <the copy's path>`; every line starts with
  `Nestwork: ` and names no invite code, key or clipboard text. (The file exists only once the
  app has reported something.)
- [ ] **22.12 A Run value Nestwork did not write is left alone.**
  Do: `Open at login` off; `reg add HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v Nestwork /d "C:\Windows\notepad.exe" /f`;
  open the menu, click `Open at login`.
  Expect: it stays unchecked and the menu shows `Could not change Open at login: the Run key has a
  Nestwork entry that Nestwork did not write; remove it, then try again`; `reg query` still shows
  notepad. Clean up:
  `reg delete HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v Nestwork /f`.
- [ ] **22.13 Windows.**
  Do: `Add a device…`. Expect the Nestwork window on its `Add a device` page with the invite part
  (22.21), as in section 19's invite checks. With a join
  request waiting on a network this PC coordinates: `1 waiting for approval…` opens the Approvals
  window. Not on any network: `Join a network…` opens the same page with the join part.
- [ ] **22.14 Rayfish not answering (optional, needs an Administrator PowerShell).**
  Do as Administrator: `Stop-Service rayfish`. Open the menu.
  Expect: `Nestwork — Disconnected` (greyed), `Rayfish does not answer`,
  `To install, update or start Rayfish, run the Nestwork installer again with -WithRayfish`; tooltip
  `Nestwork — Rayfish not answering`; no setup window rows. Then `Start-Service rayfish`: the menu
  comes back within ~5 s.
- [ ] **22.15 No WebView2 runtime (optional: a Windows 10 or Windows Sandbox without it).**
  Expect: the tray works (toggle, copy, quit); `Add a device…` / `Join a network…` and
  `Open Nestwork…` are greyed and `WebView2 runtime needed to open Nestwork's windows` is shown
  under `Add a device…`. The app looks for the
  runtime once, when it starts: after installing WebView2, quit and start the app again.
- [ ] **22.16 `--engine`, `--help`, `--version` from PowerShell.**
  `& $app --version | Write-Output` prints `Nestwork <version>`; without the pipe nothing shows
  (a Windows app has no console of its own). With the app quit and no engine running,
  `& $app --engine` returns at once and an engine runs (Task Manager shows it; `nestwork.exe engine
  status` says `running`); end it in Task Manager.

- [ ] **22.16a Second start and taskbar pin (M-R3).**
  Do: open the Nestwork window, right-click its taskbar button → **Pin to taskbar**; close the
  window. Click the pinned button. Expect: the Nestwork window opens in front (or its taskbar
  button flashes when Windows keeps another window in front: note which). Do the same from the
  Start menu's `Nestwork`. Expect: one tray icon; no second `nestwork-app.exe` stays in Task
  Manager. Quit Nestwork, click the pinned button: the app starts with its window. Sign out and
  in with Open at login on: the tray icon only, no window; then click the pinned button: the
  window opens (the pin does not carry `--autostart`).

### Nestwork window on Windows (`win` on `home` with `mac` or `linux`; X-WA4)

The same window as 19.32-19.34, with `This PC` for this computer. Start the app as in the setup
above.

- [ ] **22.17 Open.**
  Do: menu **Open Nestwork…**.
  Expect: one window titled `Nestwork`, as 19.32: sidebar `Devices` / `Files` / `Add a device`, a
  switch, on, and `Connected`; first this PC's row with `This PC`; then `DEVICES ON HOME` with each device's
  dot and the same state word as its menu row. No `This Mac` and no `Mac` anywhere in the window.
  Select the `This PC` row: **Copy name**, no **Ping**; under `Details` `ADDRESSES` and `NETWORKS`, no `LINK`.
- [ ] **22.18 Refocus, one window.**
  Do: cover the window with Notepad, then choose **Open Nestwork…** again (and, in a network with
  more than three devices, the `Open Nestwork…` at the end of `All devices (N)`).
  Expect: the same window comes to the front with keyboard focus; the taskbar shows one Nestwork
  window. Minimize it and choose **Open Nestwork…**: it is restored. An idle device shows
  `Checking…` when the window comes back to the front (click Notepad, then the window), as when
  the menu opens: at most once a minute per device. Close it with the X: the tray icon stays and
  the app keeps running (Task Manager: `nestwork-app.exe` still there).
- [ ] **22.19 Copy.**
  Do: select another device; **Copy name**, then open `Details` and each **Copy** in `ADDRESSES`;
  after each, paste into Notepad.
  Expect: `Copied` for a moment; Notepad gets exactly that `.ray` name / IPv6 address, the text
  the window shows. (These are plain copies, like the menu's `Copy name`: with clipboard history
  on, Win+V lists them.)
- [ ] **22.20 Ping.**
  Do: **Ping** on a connected device, then click it again at once.
  Expect, as 19.34: `Pinging…`, disabled; then one result beside the button (`9 ms`); under
  `Ping details` a bar per probe, `Probe 1: … ms` … `Probe 5: …`,
  `5 of 5 probes answered (0% lost); round trip min …, avg …, max ….` and `Direct link on home`
  (or `Relayed link on home`); one result for the double click. `nestwork.exe ping <name> -c 5`
  gives similar times. With that device's Rayfish down: `No reply` or
  `The ping did not finish: …`, in red.
- [ ] **22.21 Add page.**
  Do: menu **Add a device…** (window closed, then again with it open on `Devices`).
  Expect: the window opens (or comes to the front) on its `Add a device` page with
  `Create an invite, then enter its code on the new device.` and an (i) button
  and the invite part: create, **Show QR code**, **Copy** (Notepad gets the code; Win+V does not
  list it), **Revoke**, as 19.19-19.23; `Devices` then `Add a device` again drops the code (19.22).
  On a PC on no network:
  `This PC is not on a network yet.` with `Join with a code` and
  `Create a network`; joining with a code from `mac` works as 19.16.
- [ ] **22.21a Connected switch in the window (M-R4).**
  Do: click the switch at the bottom of the window's sidebar; then the menu's
  `Nestwork — Connected` row.
  Expect: as 19.35a: the window and the menu always show the same state (`Disconnecting…`,
  `Disconnected`, `Connecting…`, `Connected`); a double click makes one change; a failed click
  shows `Could not change: …` in both. With Rayfish stopped (22.14) the window's switch is greyed.

### Send files on Windows (`win2` ↔ `mac`, both on `home`; F-1)

The same as 19.38-19.43 seen from `win2`; use small test files (`Set-Content $HOME\f1.txt nestwork`).

- [ ] **22.22 CLI send and accept.**
  Do: on `mac`, `nestwork files approval on`. On `win2`, `nestwork.exe send mac $HOME\f1.txt`.
  Expect: `Offered f1.txt (10 B) to mac: Nestwork there saves it in Downloads, or it waits there
  until someone accepts it …` On `mac`, `nestwork files accept <id>` saves it to
  `/Users/<you>/Downloads/f1.txt` with the same bytes. `nestwork.exe send mac $HOME\Desktop` (a
  folder): `… is not a regular file (folders and devices are not sent)`, exit 1.
- [ ] **22.23 Window: drop, send, receive.**
  Do: select `mac`, drag `f1.txt` from Explorer onto its details (at 100 % and 150 % display
  scale: a drop on `mac`'s row in the list goes to `mac`, on `This PC`'s row is kept).
  Expect as 19.40. Then, with approval on (`nestwork.exe files approval on`), send a file from
  `mac` to `win2`. Expect as 19.41: the tray menu's
  `1 file waiting…` opens the window on `Files`; the folder line names
  `C:\Users\<you>\Downloads`; **Accept** gives `Saved f1.txt to C:\Users\<you>\Downloads\f1.txt`;
  **Show Downloads folder** opens Explorer on that folder; **Reject** leaves nothing in Downloads.
  `Get-Content C:\Users\<you>\Downloads\f1.txt -Stream Zone.Identifier` prints `[ZoneTransfer]`
  and `ZoneId=3`.
- [ ] **22.24 Progress.**
  Do: `$f = [IO.File]::Create("$HOME\big.bin"); $f.SetLength(2GB); $f.Close()` and send
  `big.bin` to `mac`; accept on `mac`. Expect: the progress bar on both sides, as 19.42. Delete
  `big.bin` on both after.
- [ ] **22.25 4 GiB limit.**
  Do: `$f = [IO.File]::Create("$HOME\huge.bin"); $f.SetLength(4GB + 1); $f.Close()`, then `nestwork.exe send mac
  $HOME\huge.bin`. Expect: `… is larger than 4 GiB, the most Rayfish takes on Windows`, exit 1, and
  nothing in `mac`'s `nestwork files`. Delete `huge.bin`.
- [ ] **22.27 Receive without approval (Windows).**
  Do: `nestwork.exe files approval off`; from `mac` send `f1.txt` and a small `f.ps1` to `win2`.
  Expect within ~5 s, no click: both in `C:\Users\<you>\Downloads`, each with a
  `Zone.Identifier` stream (`ZoneId=3`); Properties shows the "This file came from another
  computer" note; the tray menu's `Received f.ps1` opens `Files`, where **Show in folder** selects
  the file in Explorer without opening it. `%LOCALAPPDATA%\Nestwork\Logs\engine.log` names offer
  ids, never the files' text. From `mac`, send `a.lnk` (`printf x > ~/a.lnk`): it waits on
  `win2` with `Needs your OK`. Then as 19.58 with the tray app's engine. Delete the files
  after.

### Device OS on Windows (`win2` with `mac`, both on `home`; M-R5, M-R6)

- [ ] **22.26 Windows Firewall prompt at the engine's first start, and the Rayfish rule.**
  Do: on `win2`, after a fresh install with `install.ps1 -WithRayfish` (or after deleting every
  Windows Firewall rule for `nestwork-app.exe` in `wf.msc`), sign in or start the app, with `home`
  closed on both machines. Expect: within a minute `ray firewall show` lists
  `in allow tcp 47318 any home`, and `nestwork.exe status` has
  `System info port (TCP 47318): open to "home".`. Note whether Windows shows its "allow access"
  prompt for `nestwork-app.exe` and record it in the results (section 21).
  If it shows: choose **Cancel**. Expect: `mac`'s window shows the plain computer for `win2` (wait
  5 minutes with `win2` `Connected`), and in `wf.msc` an inbound block rule for `nestwork-app.exe`
  may appear. Fix it as docs/lan-access.md §6 (Windows) says for block rules (delete the block
  rule). Expect: `win2` shows the Windows icon in `mac`'s window within 5 minutes. If no prompt
  shows: `win2` shows the Windows icon in `mac`'s window within a minute of being `Connected`.
  Do: remove the `Nestwork-Mesh-In` rule (the removal script in docs/lan-access.md §6). Expect:
  within 5 minutes of the next ask (reconnect `win2`), `mac` shows the plain computer for `win2`;
  the Rayfish rule is still there and Nestwork changed no Windows Firewall rule. Add
  `Nestwork-Mesh-In` back (`install.ps1` or the hint's script). Expect: the Windows icon again
  within 5 minutes.
- [ ] **22.26 Windows Firewall prompt at the engine's first start.**
  Do: on `win2`, after a fresh install with `install.ps1` (or after deleting every Windows Firewall
  rule for `nestwork-app.exe` in `wf.msc`), sign in or start the app. Note whether Windows shows
  its "allow access" prompt for `nestwork-app.exe` and record it in the results (section 21).
  If it shows: choose **Cancel**. Expect: `mac`'s window shows no OS for `win2` (wait 5 minutes
  with `win2` `Connected`), and in `wf.msc` an inbound block rule for `nestwork-app.exe` may
  appear. Fix it as docs/lan-access.md §6 (Windows) says for block rules (delete the block rule).
  Expect: `win2` shows `Windows` in `mac`'s window within 5 minutes. If no prompt shows: `win2`
  shows `Windows` in `mac`'s window within a minute of being `Connected`.

### Device name on Windows (`win2` on `home` with `mac`; R-1)

- [ ] **22.28 Rename `This PC`.**
  Do: as 19.63-19.66 on `win2`, with `This PC` (`This PC is already named …` for the same name;
  the rights text says to run `ray set-operator <your Windows user name>` in a terminal opened as
  Administrator). Then `nestwork rename "Lab PC"` in PowerShell. Expect: as 19.67, and `mac`
  shows `lab-pc` within a minute. A new PC that joins with no name shows its own computer name
  (Settings > System > About), folded (`DESKTOP-AB12CD` → `desktop-ab12cd`).

### More coordinators on Windows (`win2` coordinates `c1test`; C-1)

- [ ] **22.29 Make coordinator from `This PC`'s window.**
  Do: as 19.69-19.74 on `win2` (after 19.71 it coordinates `c1test`), making a device that is not
  yet a coordinator one (the rights text says to run `ray set-operator <your Windows user name>`
  in a terminal opened as Administrator). Then `nestwork coordinator list` in PowerShell. Expect:
  as 19.71-19.74, the waiting line ending `(keep this PC on)`; `mac`, when on, shows the new
  coordinator within a minute.

## 23. Android app

Needs: an Android phone (Android 8 or newer, arm64) with USB debugging on, or the arm64 emulator
on an Apple silicon Mac. Build: `android/build-rust.sh`, then `cd android && ./gradlew
assembleDebug`; install: `adb install -r android/app/build/outputs/apk/debug/app-debug.apk`
(or the `nestwork-android-debug` artifact of the `android` CI job). The debug app is
`Nestwork` with id `dev.nestwork.android.dev`; it installs beside the Tailscale and Rayfish apps.

- [ ] **23.1 First connect (A1).** Do: open Nestwork. Expect: `Not connected`, `Connect to reach
  your other devices.` and **Connect**. Tap **Connect**. Expect (Android 13+, first time only):
  the notification question; either answer goes on. Expect: Android's `Connection request` for
  a VPN; tap **OK**. Expect: the switch on, `Connected`, a key icon in the status bar, and
  `Join a network` with this phone's mesh address (it starts with `2` or `3`, in `200::/7`).
  With Tailscale connected before: Tailscale shows disconnected (one VPN at a time).
- [ ] **23.2 VPN refused (A1).** Do: disconnect, then in Settings > Network > VPN remove Nestwork's
  permission if listed, open Nestwork, **Connect**, then **Cancel** in `Connection request`.
  Expect: `Not connected` and `Nestwork needs your OK to set up a VPN before it can connect.`
- [ ] **23.3 Internet still works (A1).** Connected, on Wi-Fi and then on mobile data: open a web
  page and a video app. Expect: both work as before.
- [ ] **23.4 Join (A1).** Do: on `mac`, Nestwork window > `Add a device`, make an invite code, copy it
  to the phone (e.g. a note), paste it under `Invite code`, **Join**. Expect: the network's name,
  `Connected`, `<phone name> (this device)` and the other devices with a green dot when online.
  A used or wrong code: a red reason under the button, nothing else changes.
- [ ] **23.5 Reach a device (A1).** Connected and joined: in a browser on the phone open
  `http://<mac name>.ray:<port>` of a service on `mac` (e.g. `python3 -m http.server 8000`).
  Expect: the page. Also by the mesh address `http://[<mac IPv6>]:8000`.
- [ ] **23.6 Notification (A1).** Expect while connected: one silent `Connected` notification with
  **Disconnect**. Tap **Disconnect**. Expect: the VPN key icon goes, the notification becomes
  `Not connected` with **Connect** (swipe it away to hide it); tap **Connect**: `Connected` again
  without opening the app.
- [ ] **23.7 Quick settings tile (A1).** Do: edit quick settings, add `Nestwork`. Tap it. Expect: it
  turns the connection off and on; its subtitle says `Connected` / `Not connected`. With the VPN
  permission removed (23.2), a tap opens Nestwork, which asks for it. Right after installing a
  new build the tile may show its old state until it is tapped once.
- [ ] **23.8 Same identity (A0).** Do: rotate the phone, then swipe Nestwork away and open it again.
  Expect: the same address both times.
- [ ] **23.9 Network change (A1).** Connected: switch Wi-Fi off and on, then airplane mode on and off.
  Expect: within about 30 s the devices answer again (23.5 works), with no reconnect by hand.
- [ ] **23.10 App killed (A1).** Connected: in Settings > Apps > Nestwork, **Force stop**. Expect:
  the VPN key icon goes; opening Nestwork shows `Not connected`. Android does not restart it on
  its own; for that, turn on Settings > Network > VPN > Nestwork > **Always-on VPN**, and repeat:
  Android reconnects Nestwork by itself.
- [ ] **23.11 Devices (A2).** Connected and joined, with `mac` and `win` on the network. Expect: each
  network as a heading, `<phone> (this device)`, then the devices, online ones first, a green dot
  for online and grey for offline, each with its mesh address. Type part of a name in `Search`:
  only matching devices stay; clear it: all come back.
- [ ] **23.12 Device page (A2).** Tap `mac`. Expect: its name, `Connected`/`Online`/`Offline`, `Name
  (Magic DNS)` (`<host>.<network>.ray`; absent when the name has characters outside `a-z0-9-`),
  `IPv6`, `Network`, `Endpoint ID`. Tap a row: the value is copied (Android 13+ shows its own
  confirmation; older: `Copied`). **Check connection**: `Reachable (answered in N ms)`; with `mac`
  asleep or offline: `No answer. The device may be asleep or offline.` within 20 s. Back (gesture
  or arrow) returns to the list.
- [ ] **23.13 Pin (A2).** On `mac`'s page tap **Pin**, go back. Expect: a `Pinned` section on top with
  `mac`, and `mac` no longer under its network. Swipe Nestwork away and reopen: still pinned.
  **Unpin**: back under its network.
- [ ] **23.14 Device leaves (A2).** With `win`'s page open, remove `win` from the network (or kick it on
  a coordinator). Expect: `This device is no longer on the network.` with **Back**.
- [ ] **23.15 Keyboard (A2).** On `Join a network`, tap `Invite code`. Expect: **Join** stays visible
  above the keyboard; the keyboard's Go key joins too.
