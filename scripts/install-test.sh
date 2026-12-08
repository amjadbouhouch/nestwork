#!/usr/bin/env bash
# Tests for install.sh (scripts/install.sh.in, plan-xplat §4 X3), offline, no
# sudo, never the real HOME or /Applications:
# - fixture archives in the release layout (scripts/package-release.sh) for
#   three versions, served from a file:// directory;
# - each case renders its own installer with `release-steps.sh
#   render-install-test` (file:// base, temp app folder, temp tty file) and
#   runs it with `env -i`, a temp HOME whose path has spaces, and a PATH of
#   stubs (uname, id, sysctl, launchctl, pgrep, open, sudo, systemctl, wget,
#   ldd, getconf, curl wrapper) plus symlinks to the real tools it may use;
# - every stub logs its argv; `sudo` records its argv byte for byte.
# Run by scripts/check.sh (a few seconds) on Linux and macOS. NWT_SHELLS
# (default: sh, plus dash when installed) picks the shells install.sh runs under.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)

case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*)
        echo "install-test.sh: skipped on Windows (install.sh is for macOS and Linux)"
        exit 0
        ;;
esac

tmp=$(mktemp -d)
tmp=$(cd "$tmp" && pwd -P)
cleanup() {
    # Fake app processes started by the cases.
    if [[ -f "$tmp/pids" ]]; then
        while read -r p; do kill "$p" 2>/dev/null || true; done <"$tmp/pids"
    fi
    chmod -R u+w "$tmp" 2>/dev/null || true
    rm -rf -- "$tmp"
}
trap cleanup EXIT

steps="$root/scripts/release-steps.sh"
template="$root/scripts/install.sh.in"
V=1.2.3 OLD=1.2.2 NEW=1.3.0
UID_FAKE=501
RAYFISH=v0.5.21

tests=0
ok() {
    tests=$((tests + 1))
    echo "ok - $1 ($((SECONDS - last))s)"
    last=$SECONDS
}
last=$SECONDS
fail() {
    echo "FAIL - $*" >&2
    exit 1
}

# --- Fixtures ----------------------------------------------------------------
fx="$tmp/fx"
mkdir -p "$fx"
echo '<html></html>' >"$fx/notices.html"
# make_release <version>: the four Unix archives under $tmp/srv/v<version>,
# and a stand-in for the Windows zip (install.sh never fetches it; rendering
# needs all five, scripts/install-test.ps1 tests the real one).
make_release() {
    local v=$1 d="$fx/$1" app
    mkdir -p "$d/app/Nestwork.app/Contents/MacOS" "$d/app/Nestwork.app/Contents/Resources" \
        "$d/app/Nestwork.app/Contents/_CodeSignature"
    app="$d/app/Nestwork.app"
    # The stand-in script's own $1 stays literal.
    # shellcheck disable=SC2016
    printf '#!/bin/sh\n[ "${1:-}" = --version ] && echo "nestwork %s"\nexit 0\n' "$v" >"$d/nestwork"
    cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>app.nestwork.Nestwork</string>
	<key>CFBundleShortVersionString</key>
	<string>$v</string>
</dict>
</plist>
EOF
    printf '#!/bin/sh\nexit 0\n' >"$app/Contents/MacOS/Nestwork"
    chmod 0755 "$app/Contents/MacOS/Nestwork"
    echo APPL >"$app/Contents/PkgInfo"
    echo icon >"$app/Contents/Resources/icon.icns"
    echo sig >"$app/Contents/_CodeSignature/CodeResources"
    for p in macos-arm64 macos-x86_64 linux-x86_64 linux-aarch64; do
        local -a with_app=()
        [[ "$p" == macos-* ]] && with_app=(--app "$app")
        "$root/scripts/package-release.sh" --platform "$p" --version "$v" --cli "$d/nestwork" \
            ${with_app[@]+"${with_app[@]}"} --notices "$fx/notices.html" --out "$tmp/srv/v$v" >/dev/null
    done
    echo "windows stand-in $v" >"$tmp/srv/v$v/nestwork-v$v-windows-x86_64.zip"
}
for v in "$OLD" "$V" "$NEW"; do make_release "$v"; done

# Rayfish pins (the real table's shape) and a root script that carries the
# macOS pins and every character a shell could misread.
pin_a=aaac175f41ab7bf7290508676cd6cf9f9b1dac4382f942d3cceab914818ba9fb
pin_x=d652f491dcef46dfb5857919464502182fe5ef698193ce9ded92ca5489459f88
pin_lx=b5655879080499b9b31ab9b65f2ebcd11676c023626b070679e7c8c09b58b3dd
pin_la=bdf6205016acc4af3cc91f5f87c881d659b07bcca552484ad9581027db412c61
pin_lxm=82a18d9d0cbf1b48417ec48c3c8a9487336429eb65d3c42535927cdafdccb4b4
pin_lam=49e0e1282918b1ddccb3f8afd86c146d22a1ac14fc4467f85772a174328e75b2
cat >"$fx/pins.txt" <<EOF
ray-macos-aarch64 $pin_a
ray-macos-x86_64 $pin_x
ray-linux-x86_64 $pin_lx
ray-linux-aarch64 $pin_la
ray-linux-x86_64-musl $pin_lxm
ray-linux-aarch64-musl $pin_lam
ray-windows-x86_64.msi addfd26108a8e2bd9f8931e3a0956e50ed465d1727b967fddd26e32717a13d50
EOF
cat >"$fx/root.sh" <<EOF
#!/bin/sh
# fake root script: 'single' "double" \$HOME \`backticks\` && || ; \\ & * ?
RAY_VERSION='0.5.21'
SHA256_AARCH64='$pin_a'
SHA256_X86_64='$pin_x'
	tabbed line
echo "\$@"
EOF

# render <out> <version> <apps dir> <tty file> [base]
render() {
    "$steps" render-install-test "${5:-file://$tmp/srv/}" "$3" "$4" "$template" "$1" "$2" "$RAYFISH" \
        "$tmp/srv/v$2" "$fx/pins.txt" "$fx/root.sh" >/dev/null
}

# --- Stubs and tools -----------------------------------------------------------
stubs="$tmp/stubs"
tools="$tmp/tools"
mkdir -p "$stubs" "$tools"
real_curl=$(command -v curl)
for t in sh dash bash tar gzip mktemp cp mv rm mkdir chmod cat awk sed grep sleep tail head tr ls env \
    cut sort find ln basename dirname wc touch perl sha256sum shasum cmp printf true false; do
    p=$(command -v "$t" 2>/dev/null) || continue
    [[ "$p" == /* ]] || continue # a shell builtin only
    ln -s "$p" "$tools/$t"
done
# stub <name> <body>: a /bin/sh script that logs "name [arg]..." to $NWT/calls.
stub() {
    {
        echo '#!/bin/sh'
        # shellcheck disable=SC2016 # expanded by the stub, not here
        echo '{ printf "%s" "'"$1"'"; for a in "$@"; do printf " [%s]" "$a"; done; echo; } >>"$NWT/calls"'
        echo "$2"
    } >"$stubs/$1"
    chmod 0755 "$stubs/$1"
}
# shellcheck disable=SC2016 # all bodies run in the stubs
{
    stub uname 'case $1 in -s) cat "$NWT/uname_s" ;; -m) cat "$NWT/uname_m" ;; *) exit 1 ;; esac'
    stub id '[ "$1" = -u ] && cat "$NWT/uid"'
    stub sysctl '[ "$*" = "-n sysctl.proc_translated" ] && [ -f "$NWT/rosetta" ] && echo 1; exit 0'
    stub launchctl 'uid=$(cat "$NWT/uid")
case $1 in
  print) [ "$2" = "gui/$uid/app.nestwork.Nestwork.engine" ] && [ -f "$NWT/engine_loaded" ] ;;
  bootout) if [ "$2" = "gui/$uid/app.nestwork.Nestwork.engine" ] && [ -f "$NWT/engine_loaded" ]; then rm "$NWT/engine_loaded"; elif [ "$2" = "gui/$uid/app.nestwork.Nestwork.app" ]; then exit 3; else exit 3; fi ;;
  bootstrap) [ "$2" = "gui/$uid" ] && [ -f "$3" ] && touch "$NWT/engine_loaded" ;;
  *) exit 1 ;;
esac'
    # The fake app is a real process ($NWT/app_pid) so the installer's kill works.
    stub pgrep '[ "$1 $2 $3" = "-U $(cat "$NWT/uid") -f" ] && [ "$4" = "/Nestwork\.app/Contents/MacOS/Nestwork\$" ] || exit 2
# A killed stand-in can stay a zombie where nobody reaps orphans (a CI
# container'"'"'s pid 1): kill -0 still succeeds, so read its /proc state.
p=$(cat "$NWT/app_pid" 2>/dev/null) || exit 1
kill -0 "$p" 2>/dev/null || exit 1
if [ -r "/proc/$p/stat" ] && [ "$(cut -d" " -f3 "/proc/$p/stat")" = Z ]; then exit 1; fi
echo "$p"'
    stub open 'exit 0'
    stub sudo 'n=$(($(cat "$NWT/sudo_count" 2>/dev/null || echo 0) + 1)); echo "$n" >"$NWT/sudo_count"
printf "%s\0" "$@" >"$NWT/sudo.$n"
exit "$(cat "$NWT/sudo_exit" 2>/dev/null || echo 0)"'
    stub systemctl '[ "$*" = "--user is-active --quiet nestwork.service" ] && { [ -f "$NWT/unit_active" ]; exit; }
[ "$*" = "--user restart nestwork.service" ]'
    stub ldd 'if [ -f "$NWT/musl" ]; then echo "musl libc (x86_64)" >&2; exit 1; fi; echo "ldd (GNU libc) 2.36"'
    stub getconf '[ "$1" = GNU_LIBC_VERSION ] && [ -f "$NWT/glibc" ] && echo "glibc $(cat "$NWT/glibc")"'
    stub curl "exec '$real_curl' \"\$@\""
    # GNU wget, as strict as needed: -q -O <file> <url>; file:// stands in for https.
    stub wget '[ "$1" = --help ] && { echo "GNU Wget 1.21"; exit 0; }
eval "url=\${$#}"; out=""; prev=""
for a in "$@"; do [ "$prev" = -O ] && out=$a; prev=$a; done
[ -n "$out" ] || exit 2
case $url in file://*) cat "${url#file://}" >"$out" ;; *) exit 4 ;; esac'
}

# --- Running a case ------------------------------------------------------------
# new_case <name> [linux|macos] [arch]: sets C (case dir), H (HOME, with
# spaces), A (system app folder), NWT (stub state), TTYF, I (installer for V).
new_case() {
    C="$tmp/cases/${NWT_SH##*/}/$1"
    H="$C/home dir/with space"
    A="$C/Applications"
    NWT="$C/state"
    TTYF="$C/tty"
    I="$C/install.sh"
    mkdir -p "$H" "$A" "$NWT" "$C/tmp"
    echo "$UID_FAKE" >"$NWT/uid"
    case ${2:-macos} in
        macos) echo Darwin >"$NWT/uname_s" && echo "${3:-arm64}" >"$NWT/uname_m" ;;
        linux) echo Linux >"$NWT/uname_s" && echo "${3:-x86_64}" >"$NWT/uname_m" ;;
    esac
    : >"$NWT/calls"
    render "$I" "$V" "$A" "$TTYF"
    BIN="$stubs:$tools"
}
# run [installer] -- args...: runs it; sets OUT (stdout+stderr) and RC.
run() {
    local inst=$I
    if [[ "$1" != -- ]]; then
        inst=$1
        shift
    fi
    shift
    RC=0
    OUT=$(env -i HOME="$H" PATH="$BIN" TMPDIR="$C/tmp" NWT="$NWT" SHELL=/bin/zsh \
        "$NWT_SH" "$inst" "$@" 2>&1 </dev/null) || RC=$?
}
expect_rc() { [[ "$RC" == "$1" ]] || fail "$2: exit $RC, want $1; output: $OUT"; }
expect_out() { [[ "$OUT" =~ $1 ]] || fail "$2: output does not match /$1/: $OUT"; }
called() { grep -qF -- "$1" "$NWT/calls"; }
no_sudo() { [[ ! -e "$NWT/sudo_count" ]] || fail "$1: sudo was called"; }
# snap <dir>: names, modes, sizes and contents of everything under it.
snap() { (cd "$1" && find . -exec ls -ld {} + | awk '{ $6 = $7 = $8 = ""; print }' | LC_ALL=C sort && find . -type f -exec cksum {} + | LC_ALL=C sort); }
# What an installer run may change: HOME, the app folder, TMPDIR.
snap_case() { snap "$C/home dir" && snap "$C/tmp" && if [[ -d "$A" ]]; then snap "$A"; fi; }
# A stand-in for the running menu bar app: a process that is not our child
# (a reaped zombie would still answer kill -0).
start_app() {
    (
        sleep 300 >/dev/null 2>&1 &
        echo $! >"$NWT/app_pid"
        echo $! >>"$tmp/pids"
    )
}
# A pid that is running (a zombie is not: see the pgrep stub).
app_alive() {
    kill -0 "$1" 2>/dev/null || return 1
    [[ ! -r "/proc/$1/stat" || "$(cut -d" " -f3 "/proc/$1/stat")" != Z ]]
}
app_ver() { awk '/<string>[0-9]/ { gsub(/.*<string>|<\/string>.*/, ""); print }' "$1/Nestwork.app/Contents/Info.plist"; }
engine_plist() {
    mkdir -p "$H/Library/LaunchAgents"
    printf '<plist><dict>\n<key>Label</key>\n<string>%s</string>\n</dict></plist>\n' "$1" \
        >"$H/Library/LaunchAgents/$1.plist"
}

suite() {
    echo "# install.sh under $NWT_SH"

    # -- Render ---------------------------------------------------------------
    new_case render-prod
    "$steps" render-install "$template" "$C/prod.sh" "$V" "$RAYFISH" "$tmp/srv/v$V" "$fx/pins.txt" "$fx/root.sh" >/dev/null
    grep -qx "BASE_URL='https://github.com/amjadbouhouch/nestwork/releases/download/'" "$C/prod.sh" || fail "prod base URL"
    for line in "PROTO='=https'" "SYSTEM_APPS='/Applications'" "TTY='/dev/tty'" "NESTWORK_VERSION='$V'" \
        "RAYFISH_VERSION='${RAYFISH#v}'"; do
        grep -qxF "$line" "$C/prod.sh" || fail "prod constant missing: $line"
    done
    grep -qxF "$(sed -n 2p "$fx/root.sh")" "$C/prod.sh" || fail "root script not baked in"
    sum=$(cd "$tmp/srv/v$V" && { sha256sum "nestwork-v$V-linux-aarch64.tar.gz" 2>/dev/null || shasum -a 256 "nestwork-v$V-linux-aarch64.tar.gz"; })
    grep -qx "SHA256_LINUX_AARCH64='${sum%% *}'" "$C/prod.sh" || fail "archive hash not baked in"
    grep -qx "ray-linux-x86_64-musl $pin_lxm" "$C/prod.sh" || fail "pins not baked in"
    ! grep -q '@[A-Z0-9_]*@' "$C/prod.sh" || fail "placeholder left: $(grep -o '@[A-Z0-9_]*@' "$C/prod.sh")"
    # shellcheck disable=SC2016 # the literal last line
    [[ "$(tail -n 1 "$C/prod.sh")" == '{ main "$@"; }' ]] || fail "main is not on the last line"
    ok render_production_constants
    if "$steps" render-install-test "https://example.com/x/" "$A" "$TTYF" "$template" "$C/x.sh" "$V" "$RAYFISH" \
        "$tmp/srv/v$V" "$fx/pins.txt" "$fx/root.sh" >/dev/null 2>&1; then
        fail "test render took an https base"
    fi
    sed "s/^SHA256_X86_64=.*/SHA256_X86_64='$pin_lx'/" "$fx/root.sh" >"$C/root-bad.sh"
    if "$steps" render-install "$template" "$C/x.sh" "$V" "$RAYFISH" "$tmp/srv/v$V" "$fx/pins.txt" "$C/root-bad.sh" >/dev/null 2>&1; then
        fail "render took a root script with another pin"
    fi
    { cat "$fx/root.sh"; echo NESTWORK_ROOT_SCRIPT_END; } >"$C/root-end.sh"
    if "$steps" render-install "$template" "$C/x.sh" "$V" "$RAYFISH" "$tmp/srv/v$V" "$fx/pins.txt" "$C/root-end.sh" >/dev/null 2>&1; then
        fail "render took a root script with the here-document marker"
    fi
    grep -v '^ray-linux-aarch64-musl ' "$fx/pins.txt" >"$C/pins-short.txt"
    if "$steps" render-install "$template" "$C/x.sh" "$V" "$RAYFISH" "$tmp/srv/v$V" "$C/pins-short.txt" "$fx/root.sh" >/dev/null 2>&1; then
        fail "render took pins without ray-linux-aarch64-musl"
    fi
    [[ ! -e "$C/x.sh" ]] || fail "a refused render left a file"
    ok render_refuses_bad_inputs

    # -- Refusals before anything is written ------------------------------------
    for os_arch in "FreeBSD amd64" "Darwin i386" "Linux armv7l" "Linux riscv64"; do
        new_case "refuse-${os_arch// /-}"
        echo "${os_arch% *}" >"$NWT/uname_s"
        echo "${os_arch#* }" >"$NWT/uname_m"
        before=$(snap_case)
        run -- --with-rayfish --modify-path
        expect_rc 1 "unsupported $os_arch"
        expect_out 'is not supported' "unsupported $os_arch"
        [[ "$(snap_case)" == "$before" ]] || fail "unsupported $os_arch wrote something"
        [[ "$(grep -cvE '^uname ' "$NWT/calls")" == 0 ]] || fail "unsupported $os_arch ran: $(cat "$NWT/calls")"
    done
    ok unknown_os_or_arch_refused_nothing_written

    new_case usage
    before=$(snap_case)
    run -- --frobnicate
    expect_rc 2 "unknown option"
    run -- --uninstall --with-rayfish
    expect_rc 2 "--uninstall --with-rayfish"
    run -- --purge
    expect_rc 2 "--purge without --uninstall"
    [[ "$(snap_case)" == "$before" && ! -s "$NWT/calls" ]] || fail "usage errors wrote or ran something"
    run -- --help
    expect_rc 0 "--help"
    expect_out '--with-rayfish' "--help"
    ok usage_errors_exit_2_nothing_written

    # Hashes from the real archives, downloads from a tampered copy.
    new_case mismatch linux
    cp -R "$tmp/srv" "$C/srv"
    printf 'tampered' >>"$C/srv/v$V/nestwork-v$V-linux-x86_64.tar.gz"
    render "$I" "$V" "$A" "$TTYF" "file://$C/srv/"
    run --
    expect_rc 1 "hash mismatch"
    expect_out 'does not match the SHA-256' "hash mismatch"
    [[ ! -e "$H/.local" ]] || fail "hash mismatch installed something"
    [[ -z "$(ls -A "$C/tmp")" ]] || fail "hash mismatch left $(ls -A "$C/tmp")"
    no_sudo "hash mismatch"
    ok hash_mismatch_installs_nothing_and_removes_temp

    # A download cut short: every prefix that ends inside the last line (up to
    # its closing brace; only the final newline may be missing), and random
    # cuts elsewhere, runs nothing.
    new_case truncated linux
    size=$(wc -c <"$I" | tr -d ' ')
    cuts=$(
        for ((i = size - 20; i < size - 1; i++)); do echo "$i"; done
        for _ in $(seq 1 24); do echo $(((RANDOM * 32768 + RANDOM) % size)); done
    )
    while read -r n; do
        head -c "$n" "$I" >"$C/cut.sh"
        before=$(snap "$H")
        run "$C/cut.sh" -- --uninstall --purge --yes
        [[ ! -s "$NWT/calls" ]] || fail "script cut at byte $n of $size ran: $(cat "$NWT/calls")"
        [[ "$(snap "$H")" == "$before" ]] || fail "script cut at byte $n wrote to HOME"
    done <<<"$cuts"
    ok truncated_script_runs_nothing

    # -- Linux --------------------------------------------------------------------
    new_case linux-fresh linux aarch64
    run --
    expect_rc 0 "linux install"
    [[ "$("$H/.local/bin/nestwork" --version)" == "nestwork $V" ]] || fail "linux CLI not installed"
    [[ -n "$(find "$H/.local/bin" -maxdepth 0 -type d -perm 755)" ]] || fail "\$HOME/.local/bin is not 0755"
    called "curl [--proto] [=file] [--proto-redir] [=file] [--tlsv1.2]" || fail "curl flags: $(cat "$NWT/calls")"
    called "nestwork-v$V-linux-aarch64.tar.gz" || fail "wrong archive"
    expect_out 'PATH does not include ~/.local/bin' "linux PATH hint"
    [[ ! -e "$H/.profile" && ! -e "$H/.zprofile" ]] || fail "PATH modified without --modify-path"
    [[ ! -e "$A/Nestwork.app" ]] || fail "linux installed an app"
    no_sudo "linux install"
    ok linux_install_cli_per_user
    ok path_not_modified_without_modify_path
    ok home_with_spaces

    new_case linux-wget linux
    mkdir -p "$C/bin"
    for f in "$stubs"/*; do [[ "$(basename "$f")" == curl ]] || ln -s "$f" "$C/bin/"; done
    BIN="$C/bin:$tools"
    run --
    expect_rc 0 "wget install"
    called "wget [--https-only] [--secure-protocol=TLSv1_2] [-q] [-O]" || fail "wget not used: $(cat "$NWT/calls")"
    ! called "curl " || fail "curl used although missing"
    [[ -x "$H/.local/bin/nestwork" ]] || fail "wget path installed nothing"
    ok no_curl_uses_wget

    new_case linux-same linux
    run --
    expect_rc 0 "first install"
    : >"$NWT/calls"
    before=$(snap_case)
    run --
    expect_rc 0 "same version"
    expect_out "Nestwork $V is already installed" "same version"
    [[ "$(snap_case)" == "$before" ]] || fail "same version changed files"
    ! called "curl " || fail "same version downloaded"
    ok same_version_exit_0_no_changes

    new_case linux-upgrade linux
    render "$C/old.sh" "$OLD" "$A" "$TTYF"
    run "$C/old.sh" --
    expect_rc 0 "old install"
    touch "$NWT/unit_active"
    run --
    expect_rc 0 "upgrade"
    [[ "$("$H/.local/bin/nestwork" --version)" == "nestwork $V" ]] || fail "upgrade did not replace the CLI"
    called "systemctl [--user] [restart] [nestwork.service]" || fail "user unit not restarted"
    [[ ! "$OUT" =~ "going back" ]] || fail "upgrade warned about a downgrade"
    ok linux_upgrade_restarts_user_unit

    new_case linux-downgrade linux
    render "$C/new.sh" "$NEW" "$A" "$TTYF"
    run "$C/new.sh" --
    run -- --no-start
    expect_rc 0 "downgrade"
    expect_out "Nestwork $NEW is installed; going back to $V" "downgrade warning"
    [[ "$("$H/.local/bin/nestwork" --version)" == "nestwork $V" ]] || fail "downgrade did not install $V"
    ok downgrade_allowed_with_warning

    new_case linux-path linux
    run -- --modify-path
    run -- --modify-path
    [[ "$(grep -c 'added by the Nestwork installer' "$H/.zprofile")" == 1 ]] || fail "PATH line not added exactly once"
    printf 'export FOO=1' >"$H/.profile" # no trailing newline
    env -i HOME="$H" PATH="$BIN" TMPDIR="$C/tmp" NWT="$NWT" SHELL=/bin/bash "$NWT_SH" "$I" --modify-path >/dev/null 2>&1
    # shellcheck disable=SC2016 # the literal line the installer writes
    [[ "$(cat "$H/.profile")" == "export FOO=1"$'\n''export PATH="$HOME/.local/bin:$PATH" # added by the Nestwork installer' ]] \
        || fail "PATH line appended badly: $(cat "$H/.profile")"
    run -- --uninstall
    [[ "$(cat "$H/.zprofile")" == "" && "$(cat "$H/.profile")" == "export FOO=1" ]] || fail "uninstall left the PATH line"
    ok modify_path_adds_one_line_uninstall_removes_it

    new_case linux-onpath linux
    BIN="$stubs:$tools:$H/.local/bin"
    run -- --modify-path
    [[ ! -e "$H/.zprofile" ]] || fail "--modify-path wrote a profile although ~/.local/bin is on PATH"
    ok modify_path_skipped_when_on_path

    for libc in gnu musl old-glibc; do
        new_case "linux-rayfish-$libc" linux
        case $libc in musl) touch "$NWT/musl" ;; old-glibc) echo 2.31 >"$NWT/glibc" ;; gnu) echo 2.39 >"$NWT/glibc" ;; esac
        run -- --with-rayfish
        expect_rc 0 "linux --with-rayfish ($libc)"
        if [[ "$libc" == gnu ]]; then
            expect_out "/ray-linux-x86_64"$'\n' "gnu asset"
            expect_out "echo '$pin_lx  ray-linux-x86_64' \\| sha256sum -c -" "gnu pin"
        else
            expect_out "/ray-linux-x86_64-musl"$'\n' "musl asset ($libc)"
            expect_out "echo '$pin_lxm  ray-linux-x86_64-musl'" "musl pin ($libc)"
        fi
        expect_out "sudo /usr/local/bin/ray set-operator $UID_FAKE" "set-operator line"
        no_sudo "linux --with-rayfish"
    done
    ok linux_with_rayfish_prints_pinned_steps_never_sudo

    # -- macOS ----------------------------------------------------------------------
    new_case mac-fresh macos arm64
    run --
    expect_rc 0 "mac install"
    [[ "$(app_ver "$A")" == "$V" ]] || fail "app not in the system folder"
    [[ "$("$H/.local/bin/nestwork" --version)" == "nestwork $V" ]] || fail "mac CLI not installed"
    called "nestwork-v$V-macos-arm64.tar.gz" || fail "wrong mac archive"
    called "open [$A/Nestwork.app]" || fail "app not opened"
    [[ -z "$(ls -A "$C/tmp")" ]] || fail "temp left behind"
    [[ "$(cd "$A" && ls -A)" == Nestwork.app ]] || fail "staging left in $A: $(ls -A "$A")"
    no_sudo "mac install"
    ok macos_install_app_and_cli

    new_case mac-rosetta macos x86_64
    touch "$NWT/rosetta"
    run -- --no-start
    called "nestwork-v$V-macos-arm64.tar.gz" || fail "Rosetta shell did not get the arm64 build"
    ! called "open " || fail "--no-start opened the app"
    new_case mac-intel macos x86_64
    run -- --no-start
    called "nestwork-v$V-macos-x86_64.tar.gz" || fail "Intel Mac did not get the x86_64 build"
    ok macos_rosetta_installs_arm64

    if [[ "$(id -u)" != 0 ]]; then
        new_case mac-readonly macos
        chmod 0555 "$A"
        run --
        expect_rc 0 "read-only /Applications"
        [[ "$(app_ver "$H/Applications")" == "$V" ]] || fail "app not in ~/Applications"
        [[ -z "$(ls -A "$A")" ]] || fail "wrote to the read-only folder"
        chmod 0755 "$A"
    fi
    new_case mac-noapps macos
    rmdir "$A"
    run --
    expect_rc 0 "no system app folder"
    [[ "$(app_ver "$H/Applications")" == "$V" ]] || fail "app not in ~/Applications (no system folder)"
    ok applications_not_writable_uses_home_applications

    new_case mac-upgrade macos
    render "$C/old.sh" "$OLD" "$A" "$TTYF"
    run "$C/old.sh" --
    engine_plist app.nestwork.Nestwork.engine
    touch "$NWT/engine_loaded"
    start_app
    app_pid=$(cat "$NWT/app_pid")
    : >"$NWT/calls"
    run --
    expect_rc 0 "mac upgrade"
    [[ "$(app_ver "$A")" == "$V" ]] || fail "app not upgraded"
    ! app_alive "$app_pid" || fail "the running app was not quit"
    order=$(grep -oE '^launchctl \[(print|bootout|bootstrap)\]|^open ' "$NWT/calls" | tr '\n' ',')
    [[ "$order" == "launchctl [print],launchctl [bootout],launchctl [bootstrap],open ," ]] \
        || fail "engine not booted out and restarted in order: $order"
    called "launchctl [bootout] [gui/$UID_FAKE/app.nestwork.Nestwork.engine]" || fail "bootout argv"
    called "launchctl [bootstrap] [gui/$UID_FAKE] [$H/Library/LaunchAgents/app.nestwork.Nestwork.engine.plist]" \
        || fail "bootstrap argv"
    [[ -f "$NWT/engine_loaded" ]] || fail "engine not running after the upgrade"
    no_sudo "mac upgrade"
    ok running_engine_booted_out_and_restarted

    new_case mac-upgrade-nostart macos
    render "$C/old.sh" "$OLD" "$A" "$TTYF"
    run "$C/old.sh" -- --no-start
    engine_plist app.nestwork.Nestwork.engine
    touch "$NWT/engine_loaded"
    run -- --no-start
    [[ ! -f "$NWT/engine_loaded" ]] || fail "--no-start restarted the engine"
    ! called "open " || fail "--no-start opened the app"
    expect_out 'stays stopped' "--no-start hint"
    ok no_start_leaves_engine_stopped

    new_case mac-cli-only macos
    run -- --cli-only
    expect_rc 0 "--cli-only"
    [[ -x "$H/.local/bin/nestwork" && ! -e "$A/Nestwork.app" && ! -e "$H/Applications" ]] || fail "--cli-only installed the app"
    if called "launchctl " || called "open "; then fail "--cli-only touched the engine or app"; fi
    ok cli_only_installs_no_app

    new_case mac-foreign macos
    mkdir -p "$A/Nestwork.app/Contents"
    printf '<plist><dict><key>CFBundleIdentifier</key><string>com.example.other</string></dict></plist>\n' \
        >"$A/Nestwork.app/Contents/Info.plist"
    before=$(snap_case)
    run --
    expect_rc 1 "foreign app"
    expect_out 'is not Nestwork' "foreign app"
    [[ "$(snap_case)" == "$before" ]] || fail "foreign app: something changed"
    ok foreign_app_not_replaced

    new_case mac-rayfish macos
    run -- --with-rayfish --no-start
    expect_rc 0 "--with-rayfish"
    [[ "$(cat "$NWT/sudo_count")" == 1 ]] || fail "sudo called $(cat "$NWT/sudo_count") times"
    printf '%s\0' /usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME=/var/root /bin/sh -c \
        "$(cat "$fx/root.sh")" nestwork-setup "$UID_FAKE" install >"$C/want-argv"
    cmp -s "$NWT/sudo.1" "$C/want-argv" || fail "sudo argv differs: $(tr '\0' '|' <"$NWT/sudo.1")"
    ok with_rayfish_calls_sudo_once_with_fixed_script

    new_case mac-rayfish-fails macos
    echo 19 >"$NWT/sudo_exit"
    run -- --with-rayfish --no-start
    expect_rc 1 "sudo failure"
    expect_out 'Rayfish was not installed' "sudo failure"
    [[ -x "$H/.local/bin/nestwork" ]] || fail "Nestwork missing after a Rayfish failure"
    new_case mac-rayfish-app macos
    mkdir -p "$A/Rayfish.app"
    run -- --with-rayfish --no-start
    expect_rc 0 "Rayfish.app present"
    no_sudo "Rayfish.app present"
    new_case mac-rayfish-root macos
    echo 0 >"$NWT/uid"
    before=$(snap_case)
    run -- --with-rayfish
    expect_rc 1 "--with-rayfish as root"
    [[ "$(snap_case)" == "$before" ]] || fail "--with-rayfish as root wrote something"
    no_sudo "--with-rayfish as root"
    ok with_rayfish_failures_and_skips

    new_case mac-uninstall macos
    run --
    mkdir -p "$H/.nestwork/run"
    echo key >"$H/.nestwork/identity.key"
    engine_plist app.nestwork.Nestwork.engine
    engine_plist app.nestwork.Nestwork.app
    engine_plist com.example.other
    touch "$NWT/engine_loaded"
    start_app
    run -- --uninstall
    expect_rc 0 "uninstall"
    [[ ! -e "$A/Nestwork.app" && ! -e "$H/.local/bin/nestwork" ]] || fail "uninstall left the app or CLI"
    [[ ! -e "$H/Library/LaunchAgents/app.nestwork.Nestwork.engine.plist" && ! -e "$H/Library/LaunchAgents/app.nestwork.Nestwork.app.plist" ]] \
        || fail "uninstall left our LaunchAgents"
    [[ -f "$H/Library/LaunchAgents/com.example.other.plist" ]] || fail "uninstall removed a foreign LaunchAgent"
    [[ "$(cat "$H/.nestwork/identity.key")" == key ]] || fail "uninstall touched ~/.nestwork"
    called "launchctl [bootout] [gui/$UID_FAKE/app.nestwork.Nestwork.engine]" || fail "engine not booted out"
    called "launchctl [bootout] [gui/$UID_FAKE/app.nestwork.Nestwork.app]" || fail "app agent not booted out"
    expect_out 'sudo ray uninstall' "Rayfish hint"
    no_sudo "uninstall"
    ok uninstall_keeps_dot_nestwork

    new_case purge linux
    run --
    mkdir -p "$H/.nestwork"
    echo key >"$H/.nestwork/identity.key"
    run -- --uninstall --purge
    expect_rc 1 "purge without a terminal"
    expect_out 'add --yes' "purge without a terminal"
    [[ -x "$H/.local/bin/nestwork" && -f "$H/.nestwork/identity.key" ]] || fail "unconfirmed purge removed something"
    echo n >"$TTYF"
    run -- --uninstall --purge
    expect_rc 1 "purge answered no"
    [[ -x "$H/.local/bin/nestwork" && -f "$H/.nestwork/identity.key" ]] || fail "purge answered no removed something"
    echo y >"$TTYF"
    run -- --uninstall --purge
    expect_rc 0 "purge answered yes"
    [[ ! -e "$H/.nestwork" && ! -e "$H/.local/bin/nestwork" ]] || fail "purge answered yes kept files"
    new_case purge-yes macos
    run -- --no-start
    mkdir -p "$H/.nestwork" "$H/Library/Logs/Nestwork"
    run -- --uninstall --purge --yes
    expect_rc 0 "purge --yes"
    [[ ! -e "$H/.nestwork" && ! -e "$H/Library/Logs/Nestwork" && ! -e "$A/Nestwork.app" ]] || fail "purge --yes kept files"
    no_sudo "purge"
    ok purge_asks_unless_yes

    new_case uninstall-nothing linux
    run -- --uninstall
    expect_rc 0 "uninstall with nothing installed"
    expect_out 'was not installed' "uninstall with nothing installed"
    ok uninstall_when_not_installed
}

# sh, plus dash or bash so that both run it (Debian's sh is dash, macOS's is bash).
shells=${NWT_SHELLS:-}
if [[ -z "$shells" ]]; then
    shells='sh'
    case "$(readlink /bin/sh 2>/dev/null || true)" in
        *dash) if command -v bash >/dev/null; then shells="sh bash"; fi ;;
        *) if command -v dash >/dev/null; then shells="sh dash"; fi ;;
    esac
fi
read -r -a shell_list <<<"$shells"
for NWT_SH in "${shell_list[@]}"; do
    NWT_SH=$(command -v "$NWT_SH")
    # Syntax under each shell first.
    "$NWT_SH" -n "$template" || fail "$template does not parse under $NWT_SH"
    suite
done

echo "install-test.sh: $tests tests passed"
