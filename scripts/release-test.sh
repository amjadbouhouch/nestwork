#!/usr/bin/env bash
# Tests for the release tooling (plan-xplat §4 X2), offline, a few seconds:
# scripts/release.sh and scripts/release-steps.sh in temp git repos (a tiny
# cargo workspace, fake `gh`, sidecars served from file:// URLs),
# scripts/package-release.sh archive layouts, and the shape of
# .github/workflows/release.yml (permissions, pins, no cache, no draft after a
# failed build). Run by scripts/check.sh.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)

case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*)
        echo "release-test.sh: skipped on Windows (releases are cut and packed on macOS/Linux)"
        exit 0
        ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

# Git and cargo for the temp repos only: no user config (signing, hooks), a
# fixed identity, no network.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=release-test GIT_AUTHOR_EMAIL=release-test@example.invalid
export GIT_COMMITTER_NAME=release-test GIT_COMMITTER_EMAIL=release-test@example.invalid
export CARGO_NET_OFFLINE=true

tests=0
ok() {
    tests=$((tests + 1))
    echo "ok - $1"
}
fail() {
    echo "FAIL - $*" >&2
    exit 1
}

# expect_fail <test name> <regex the output must match> <command...>
expect_fail() {
    local name=$1 pattern=$2 out
    shift 2
    if out=$("$@" 2>&1); then
        fail "$name: succeeded, expected a failure; output: $out"
    fi
    [[ "$out" =~ $pattern ]] || fail "$name: output does not match /$pattern/: $out"
}

# --- Fixture: a git repo with a two-crate workspace -------------------------
template="$tmp/template"
mkdir -p "$template/scripts" "$template/crates/a/src" "$template/crates/b/src"
cp "$root/scripts/release.sh" "$root/scripts/release-steps.sh" "$template/scripts/"
cp "$root/rust-toolchain.toml" "$template/"
cat >"$template/Cargo.toml" <<'EOF'
[workspace]
resolver = "3"
members = ["crates/a", "crates/b"]

[workspace.package]
version = "0.1.0"
edition = "2024"
publish = false

[workspace.dependencies]
a = { path = "crates/a" }
EOF
for c in a b; do
    cat >"$template/crates/$c/Cargo.toml" <<EOF
[package]
name = "$c"
version.workspace = true
edition.workspace = true
publish.workspace = true
EOF
    : >"$template/crates/$c/src/lib.rs"
done
printf '\n[dependencies]\na.workspace = true\n' >>"$template/crates/b/Cargo.toml"
cat >"$template/CHANGELOG.md" <<'EOF'
# Changelog

## [Unreleased]

### Added
- The first thing.

## [0.1.0] - 2026-01-01

### Added
- Something old.
EOF
(
    cd "$template"
    cargo generate-lockfile --offline -q
    git init -q -b main
    git add -A
    git commit -q -m "chore: fixture"
)

# new_repo <name>: a fresh copy of the fixture; prints its path.
new_repo() {
    cp -R "$template" "$tmp/$1"
    echo "$tmp/$1"
}

# --- scripts/release.sh ---------------------------------------------------------
repo=$(new_repo cut)
git init -q --bare "$tmp/cut-remote.git"
git -C "$repo" remote add origin "$tmp/cut-remote.git"
day_before=$(date -u +%Y-%m-%d)
out=$("$repo/scripts/release.sh" 0.2.0 2>&1) || fail "release_cuts_commit_and_annotated_tag: $out"
day_after=$(date -u +%Y-%m-%d)
[[ "$(git -C "$repo" log -1 --format=%s)" == "chore(release): v0.2.0" ]] || fail "release commit subject"
[[ "$(git -C "$repo" cat-file -t refs/tags/v0.2.0)" == tag ]] || fail "v0.2.0 is not an annotated tag"
[[ "$(git -C "$repo" rev-parse 'v0.2.0^{commit}')" == "$(git -C "$repo" rev-parse HEAD)" ]] || fail "tag is not HEAD"
[[ -z "$(git -C "$repo" status --porcelain --untracked-files=all)" ]] || fail "tree not clean after release"
[[ "$(git -C "$repo" diff --name-only HEAD~1 HEAD | LC_ALL=C sort | tr '\n' ' ')" == "CHANGELOG.md Cargo.lock Cargo.toml " ]] \
    || fail "release commit touches other files"
grep -qx 'version = "0.2.0"' "$repo/Cargo.toml" || fail "Cargo.toml not bumped"
[[ "$(grep -A1 -E '^name = "(a|b)"$' "$repo/Cargo.lock" | grep -c '^version = "0.2.0"$')" == 2 ]] \
    || fail "Cargo.lock not updated for both crates"
heading=$(sed -n '3,5p' "$repo/CHANGELOG.md" | tr '\n' '|')
[[ "$heading" == "## [Unreleased]||## [0.2.0] - $day_before|" || "$heading" == "## [Unreleased]||## [0.2.0] - $day_after|" ]] \
    || fail "CHANGELOG headings: $heading"
[[ "$(awk '/^## \[0.2.0\]/{f=1;next} /^## /{f=0} f' "$repo/CHANGELOG.md")" == *"- The first thing."* ]] \
    || fail "Unreleased notes not moved under 0.2.0"
[[ -z "$(git -C "$tmp/cut-remote.git" for-each-ref)" ]] || fail "release.sh pushed something"
[[ "$out" == *"git push --atomic origin main v0.2.0"* ]] || fail "push command not printed: $out"
ok release_cuts_commit_and_annotated_tag
ok release_never_pushes

for bad in 1.2 v1.2.3 01.2.3 1.2.3-rc.1 1.2.3+build ""; do
    repo=$(new_repo "semver-${bad:-empty}")
    expect_fail "release_refuses_bad_semver ($bad)" 'not a release version' "$repo/scripts/release.sh" "$bad"
    [[ "$(git -C "$repo" log -1 --format=%s)" == "chore: fixture" ]] || fail "bad semver made a commit"
done
ok release_refuses_bad_semver

repo=$(new_repo branch)
git -C "$repo" switch -q -c feature
expect_fail release_refuses_branch_other_than_main 'releases are cut from main' "$repo/scripts/release.sh" 0.2.0
ok release_refuses_branch_other_than_main

repo=$(new_repo detached)
git -C "$repo" switch -q --detach
expect_fail release_refuses_detached_head 'detached' "$repo/scripts/release.sh" 0.2.0
ok release_refuses_detached_head

repo=$(new_repo dirty)
: >"$repo/stray.txt"
expect_fail release_refuses_dirty_tree 'not clean' "$repo/scripts/release.sh" 0.2.0
ok release_refuses_dirty_tree

repo=$(new_repo tagged)
git -C "$repo" tag v0.2.0
expect_fail release_refuses_existing_tag 'already exists' "$repo/scripts/release.sh" 0.2.0
ok release_refuses_existing_tag

repo=$(new_repo older)
git -C "$repo" tag v0.0.1
expect_fail release_refuses_same_version 'not newer' "$repo/scripts/release.sh" 0.1.0
expect_fail release_refuses_older_version 'not newer' "$repo/scripts/release.sh" 0.0.9
ok release_refuses_version_not_newer

# First release: the workspace already has its first version and no release
# tag exists yet, so the same version is cut (only CHANGELOG.md changes).
repo=$(new_repo first)
awk '/^## \[0.1.0\]/ { exit } { print }' "$repo/CHANGELOG.md" >"$repo/CHANGELOG.new" \
    && mv "$repo/CHANGELOG.new" "$repo/CHANGELOG.md"
git -C "$repo" commit -q -am "docs: no released section"
out=$("$repo/scripts/release.sh" 0.1.0 2>&1) || fail "release_first_keeps_the_version: $out"
[[ "$(git -C "$repo" cat-file -t refs/tags/v0.1.0)" == tag ]] || fail "first release: v0.1.0 is not an annotated tag"
grep -qx 'version = "0.1.0"' "$repo/Cargo.toml" || fail "first release changed the version"
grep -q '^## \[0.1.0\] - ' "$repo/CHANGELOG.md" || fail "first release: no 0.1.0 section"
ok release_first_keeps_the_version

repo=$(new_repo empty-notes)
awk '/^### Added/ && !s { s = 1; next } /^- The first thing\./ { next } { print }' \
    "$repo/CHANGELOG.md" >"$repo/CHANGELOG.new" && mv "$repo/CHANGELOG.new" "$repo/CHANGELOG.md"
git -C "$repo" commit -q -am "docs: empty unreleased"
expect_fail release_refuses_empty_unreleased 'nothing under' "$repo/scripts/release.sh" 0.2.0
ok release_refuses_empty_unreleased

repo=$(new_repo has-section)
sed -i.bak 's/^## \[0.1.0\] - 2026-01-01$/## [0.1.1] - 2026-01-01/' "$repo/CHANGELOG.md" && rm "$repo/CHANGELOG.md.bak"
git -C "$repo" commit -q -am "docs: section"
expect_fail release_refuses_existing_changelog_section 'already has a section' "$repo/scripts/release.sh" 0.1.1
ok release_refuses_existing_changelog_section

repo=$(new_repo own-version)
sed -i.bak 's/^version.workspace = true$/version = "0.1.0"/' "$repo/crates/b/Cargo.toml" && rm "$repo/crates/b/Cargo.toml.bak"
git -C "$repo" commit -q -am "chore: b pins its own version"
out=$("$repo/scripts/release.sh" 0.2.0 2>&1) && fail "release_refuses_crate_off_workspace_version: succeeded: $out"
[[ "$out" == *"not all at 0.2.0"* ]] || fail "release_refuses_crate_off_workspace_version: $out"
[[ -z "$(git -C "$repo" status --porcelain)" ]] || fail "files not restored after a failed check"
ok release_refuses_crate_off_workspace_version

# A failure after the files were edited restores them (fake cargo whose
# `update` fails).
repo=$(new_repo restore)
mkdir -p "$tmp/failing-cargo"
real_cargo=$(command -v cargo)
cat >"$tmp/failing-cargo/cargo" <<EOF
#!/usr/bin/env bash
if [[ "\${1:-}" == update ]]; then echo "cargo update: simulated failure" >&2; exit 101; fi
exec "$real_cargo" "\$@"
EOF
chmod +x "$tmp/failing-cargo/cargo"
out=$(PATH="$tmp/failing-cargo:$PATH" "$repo/scripts/release.sh" 0.2.0 2>&1) && fail "release_restores_files_on_failure: succeeded"
[[ "$out" == *restored* ]] || fail "release_restores_files_on_failure: $out"
[[ -z "$(git -C "$repo" status --porcelain --untracked-files=all)" ]] || fail "files left modified after a failure"
[[ "$(git -C "$repo" log -1 --format=%s)" == "chore: fixture" ]] || fail "a commit was made after a failure"
git -C "$repo" rev-parse -q --verify refs/tags/v0.2.0 >/dev/null && fail "a tag was made after a failure"
ok release_restores_files_on_failure

# --- release-steps.sh: verify checks --------------------------------------------
repo=$(new_repo steps)
steps="$repo/scripts/release-steps.sh"
[[ "$("$steps" workspace-version)" == 0.1.0 ]] || fail "workspace-version"
[[ "$("$steps" version v0.1.0)" == 0.1.0 ]] || fail "version v0.1.0"
expect_fail verify_tag_must_equal_workspace_version 'does not match the workspace version 0.1.0' "$steps" version v0.2.0
expect_fail verify_tag_must_equal_workspace_version 'is not vX.Y.Z' "$steps" version 0.1.0
expect_fail verify_tag_must_equal_workspace_version 'is not vX.Y.Z' "$steps" version v0.1.0-rc.1
expect_fail verify_tag_must_equal_workspace_version 'is not vX.Y.Z' "$steps" version 'v0.1.0;id'
ok verify_tag_must_equal_workspace_version

git -C "$repo" tag -a v0.1.0 -m t
[[ "$("$steps" on-main v0.1.0 main)" == *"on main"* ]] || fail "on-main for a tag on main"
git -C "$repo" switch -q -c side
git -C "$repo" commit -q --allow-empty -m "side work"
git -C "$repo" tag -a v0.1.1 -m t
expect_fail verify_tag_not_on_main_fails 'is not on main' "$steps" on-main v0.1.1 main
git -C "$repo" tag v0.1.2
expect_fail verify_tag_must_be_annotated 'not an annotated tag' "$steps" on-main v0.1.2 main
expect_fail verify_tag_must_be_checked_out 'does not point at the checked-out commit' "$steps" on-main v0.1.0 main
git -C "$repo" switch -q main
ok verify_tag_not_on_main_fails
ok verify_tag_must_be_annotated

[[ "$("$steps" changelog 0.1.0)" == *"section for 0.1.0 found"* ]] || fail "changelog 0.1.0"
expect_fail verify_changelog_section_missing_fails "no '## \[0.2.0\]' section" "$steps" changelog 0.2.0
expect_fail verify_changelog_prefix_is_not_a_match "no '## \[0.1\]' section" "$steps" changelog 0.1
[[ "$("$steps" changelog 0.2.0 --or-unreleased 2>&1)" == *"using '## [Unreleased]'"* ]] || fail "dry-run changelog fallback"
printf '\n## [0.3.0] - 2026-02-02\n\n## [0.0.1] - 2025-01-01\n- x\n' >>"$repo/CHANGELOG.md"
expect_fail verify_changelog_empty_section_fails "no '## \[0.3.0\]' section with notes" "$steps" changelog 0.3.0
git -C "$repo" checkout -q -- CHANGELOG.md
ok verify_changelog_section_missing_fails

notes=$("$steps" notes 0.1.0 v0.5.21 owner/repo)
[[ "$notes" == "### Added"$'\n'"- Something old."$'\n\n'"## Install"* ]] || fail "notes start: $notes"
[[ "$notes" == *"nestwork-v0.1.0-macos-arm64.tar.gz"* && "$notes" == *"--repo owner/repo"* && "$notes" == *"Rayfish v0.5.21"* ]] \
    || fail "notes content: $notes"
[[ "$notes" != *"first thing"* ]] || fail "notes include Unreleased"
[[ "$notes" == *"curl -fsSL https://github.com/owner/repo/releases/latest/download/install.sh | sh"* \
    && "$notes" == *"curl -fsSL https://github.com/owner/repo/releases/download/v0.1.0/install.sh | sh"* \
    && "$notes" == *"gh attestation verify install.sh --repo owner/repo"* ]] \
    || fail "notes lack the install one-liners: $notes"
expect_fail release_notes_reject_bad_repo 'bad repository' "$steps" notes 0.1.0 v0.5.21 'owner/repo;x'
ok release_notes_from_changelog

meta='{"packages":[{"name":"ray-proto","source":"git+https://github.com/rayfish/rayfish?tag=v0.5.21#26b77034f92bdd7ca3bf34ceb8273a3f155a3c9"},{"name":"x","source":null}]}'
[[ "$("$steps" rayfish-tag <<<"$meta")" == v0.5.21 ]] || fail "rayfish-tag"
expect_fail rayfish_tag_missing_fails 'cannot find one ray-proto git tag' "$steps" rayfish-tag <<<'{"packages":[]}'
ok rayfish_tag_from_cargo_metadata

# Pins against sidecars served from a directory (file://), as Rayfish
# publishes them: "<hex>  <name>".
side="$tmp/sidecars"
mkdir -p "$side"
h1=aaac175f41ab7bf7290508676cd6cf9f9b1dac4382f942d3cceab914818ba9fb
h2=82a18d9d0cbf1b48417ec48c3c8a9487336429eb65d3c42535927cdafdccb4b4
printf 'ray-macos-aarch64 %s\nray-linux-x86_64-musl %s\n' "$h1" "$h2" >"$tmp/pins.txt"
printf '%s  ray-macos-aarch64\n' "$h1" >"$side/ray-macos-aarch64.sha256"
printf '%s  ray-linux-x86_64-musl\r\n' "$h2" >"$side/ray-linux-x86_64-musl.sha256" # CRLF, as Rayfish's Windows sidecar
[[ "$("$steps" pins "$tmp/pins.txt" "file://$side")" == "ok ray-macos-aarch64"$'\n'"ok ray-linux-x86_64-musl" ]] \
    || fail "pins equal to sidecars"
printf '%s  ray-linux-x86_64-musl\n' "${h2%?}0" >"$side/ray-linux-x86_64-musl.sha256"
expect_fail verify_pin_differs_from_sidecar_fails 'differs from the published sidecar' "$steps" pins "$tmp/pins.txt" "file://$side"
printf '%s  ray-linux-x86_64\n' "$h2" >"$side/ray-linux-x86_64-musl.sha256"
expect_fail verify_sidecar_for_other_asset_fails 'names .ray-linux-x86_64., not' "$steps" pins "$tmp/pins.txt" "file://$side"
rm "$side/ray-linux-x86_64-musl.sha256"
expect_fail verify_missing_sidecar_fails 'cannot fetch' "$steps" pins "$tmp/pins.txt" "file://$side"
printf 'ray-macos-aarch64 %s\n' "$(tr 'a-f' 'A-F' <<<"$h1")" >"$tmp/pins-upper.txt"
expect_fail verify_malformed_pin_fails 'malformed pin line' "$steps" pins "$tmp/pins-upper.txt" "file://$side"
: >"$tmp/pins-empty.txt"
expect_fail verify_no_pins_fails 'no pins' "$steps" pins "$tmp/pins-empty.txt" "file://$side"
ok verify_pin_differs_from_sidecar_fails

# ci-green and prepare-publish against a fake `gh`: it prints the next line
# of $FAKE_GH_DIR/replies (one reply per call, "|" for newlines) and logs
# every call to $FAKE_GH_DIR/calls.
fake="$tmp/fake-gh"
mkdir -p "$fake/bin"
cat >"$fake/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "$*" >>"$FAKE_GH_DIR/calls"
n=$(($(wc -l <"$FAKE_GH_DIR/calls")))
reply=$(sed -n "${n}p" "$FAKE_GH_DIR/replies")
if [[ "$reply" == FAIL ]]; then echo "gh: HTTP 403" >&2; exit 1; fi
[[ -z "$reply" ]] || printf '%s\n' "$reply" | tr '|' '\n'
EOF
chmod +x "$fake/bin/gh"
sha=0123456789abcdef0123456789abcdef01234567
# gh_case <replies (one per line)>: resets the fake.
gh_case() {
    rm -f "$fake/calls"
    printf '%s\n' "$@" >"$fake/replies"
    touch "$fake/calls"
}
with_gh() { PATH="$fake/bin:$PATH" FAKE_GH_DIR="$fake" GITHUB_REPOSITORY=owner/repo CI_POLL_SECONDS=0 "$@"; }

gh_case "completed failure|completed success"
with_gh "$steps" ci-green "$sha" >/dev/null || fail "ci-green with one successful run"
[[ "$(cat "$fake/calls")" == "api repos/owner/repo/actions/workflows/ci.yml/runs?head_sha=$sha&per_page=100 --jq"* ]] \
    || fail "ci-green asked gh: $(cat "$fake/calls")"
gh_case "" "in_progress none" "completed success"
with_gh "$steps" ci-green "$sha" >/dev/null || fail "ci-green waits for a running CI"
[[ "$(wc -l <"$fake/calls" | tr -d ' ')" == 3 ]] || fail "ci-green polled $(wc -l <"$fake/calls") times, want 3"
gh_case "completed failure|completed cancelled"
expect_fail verify_ci_not_green_fails 'finished without success' with_gh "$steps" ci-green "$sha"
gh_case "" "" "" "" "" "" "" "" "" ""
expect_fail verify_ci_timeout_fails 'no successful CI' with_gh env CI_WAIT_SECONDS=1 CI_POLL_SECONDS=1 "$steps" ci-green "$sha"
gh_case FAIL
expect_fail verify_ci_api_error_fails 'cannot read the CI runs' with_gh "$steps" ci-green "$sha"
expect_fail verify_ci_bad_sha_fails 'bad commit' with_gh "$steps" ci-green 'HEAD;x'
ok verify_ci_green_required

gh_case "11 true|12 true" "" ""
out=$(with_gh "$steps" prepare-publish v0.1.0) || fail "prepare-publish with drafts: $out"
[[ "$(sed -n '2,3p' "$fake/calls" | tr '\n' '|')" == "api -X DELETE repos/owner/repo/releases/11|api -X DELETE repos/owner/repo/releases/12|" ]] \
    || fail "drafts not deleted: $(cat "$fake/calls")"
gh_case "21 true|22 false"
expect_fail rerun_never_replaces_published_release 'already published' with_gh "$steps" prepare-publish v0.1.0
[[ "$(wc -l <"$fake/calls" | tr -d ' ')" == 1 ]] || fail "a release was deleted next to a published one"
gh_case ""
with_gh "$steps" prepare-publish v0.1.0 >/dev/null || fail "prepare-publish with no release"
[[ "$(wc -l <"$fake/calls" | tr -d ' ')" == 1 ]] || fail "prepare-publish deleted with no release"
ok rerun_replaces_draft_release
ok rerun_never_replaces_published_release

files="$tmp/files"
mkdir -p "$files"
for p in macos-arm64 macos-x86_64 linux-x86_64 linux-aarch64; do echo "$p" >"$files/nestwork-v1.2.3-$p.tar.gz"; done
echo win >"$files/nestwork-v1.2.3-windows-x86_64.zip"
"$steps" archives "$files" 1.2.3 >/dev/null || fail "archives: the five"
mv "$files/nestwork-v1.2.3-windows-x86_64.zip" "$files/nestwork-v1.2.3-windows-x86_64.tar.gz"
expect_fail release_archives_exact_set 'want' "$steps" archives "$files" 1.2.3
mv "$files/nestwork-v1.2.3-windows-x86_64.tar.gz" "$files/nestwork-v1.2.3-windows-x86_64.zip"
expect_fail release_archives_exact_set 'want' "$steps" archives "$files" 1.2.4
echo x >"$files/extra.txt"
expect_fail release_archives_exact_set 'want' "$steps" archives "$files" 1.2.3
rm "$files/extra.txt" "$files/nestwork-v1.2.3-linux-aarch64.tar.gz"
expect_fail release_archives_exact_set 'want' "$steps" archives "$files" 1.2.3
echo linux-aarch64 >"$files/nestwork-v1.2.3-linux-aarch64.tar.gz"
ok release_archives_exact_set

mkdir -p "$tmp/sums" && printf 'abc\n' >"$tmp/sums/b.tar.gz" && : >"$tmp/sums/a.tar.gz" && echo old >"$tmp/sums/SHA256SUMS"
want="e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  a.tar.gz
edeaaff3f1774ad2888673770c6d64097e391bc362d7d6fb34982ddf0efd18cb  b.tar.gz"
[[ "$("$steps" sums "$tmp/sums")" == "$want" ]] || fail "SHA256SUMS: $("$steps" sums "$tmp/sums")"
ok sha256sums_sorted_and_checkable

# --- release-steps.sh render-install-ps1 ------------------------------------------
# The real template, the real elevated script (nest-ui WINDOWS_SCRIPT) and
# L5's real firewall rule scripts; archives are the five fixture files above.
ps_template="$root/scripts/install.ps1.in"
elev="$root/crates/nest-ui/src/install/rayfish_windows.ps1"
msi_pin=$(sed -n "s/^\$MsiSha256 = '\([0-9a-f]*\)'\$/\1/p" "$elev")
ray_ver=$(sed -n "s/^\$RayVersion = '\([0-9.]*\)'\$/\1/p" "$elev")
[[ "$msi_pin" =~ ^[0-9a-f]{64}$ && "$ray_ver" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "cannot read the elevated script's pin and version"
printf 'ray-macos-aarch64 %s\nray-windows-x86_64.msi %s\n' "$h1" "$msi_pin" >"$tmp/pins-win.txt"
# WINDOWS_RULE_SCRIPT and WINDOWS_RULE_REMOVE as the nest-core examples print
# them: the lines between `pub const NAME: &str = "\` and `";` (no escapes;
# crates/nest-ui/src/install/tests.rs checks this reading against the consts).
rule_const() {
    awk -v name="$1" '$0 == "pub const " name ": &str = \"\\" { inside = 1; next } inside && $0 == "\";" { exit } inside { print }' \
        "$root/crates/nest-core/src/services/host_fw.rs"
}
rule_const WINDOWS_RULE_SCRIPT >"$tmp/rule-add.ps1"
rule_const WINDOWS_RULE_REMOVE >"$tmp/rule-remove.ps1"
[[ "$(head -n 1 "$tmp/rule-add.ps1")" == '& {' && "$(wc -l <"$tmp/rule-remove.ps1")" -eq 1 ]] || fail "cannot read L5's rule scripts"
rules=("$tmp/rule-add.ps1" "$tmp/rule-remove.ps1")
win_sum=$(cd "$files" && { sha256sum nestwork-v1.2.3-windows-x86_64.zip 2>/dev/null || shasum -a 256 nestwork-v1.2.3-windows-x86_64.zip; })
win_sum=${win_sum%% *}
ps1="$tmp/install.ps1"
"$steps" render-install-ps1 "$ps_template" "$ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$elev" "${rules[@]}" >/dev/null \
    || fail "render-install-ps1 failed"
for line in "    \$NestworkVersion = '1.2.3'" \
    "    \$BaseUrl = 'https://github.com/amjadbouhouch/nestwork/releases/download/'" \
    "    \$ArchiveSha256 = '$win_sum'" "    \$RayfishVersion = '$ray_ver'"; do
    grep -qxF "$line" "$ps1" || fail "install.ps1 constant missing: $line"
done
! grep -q '@[A-Z0-9_]*@' "$ps1" || fail "install.ps1 placeholder left: $(grep -o '@[A-Z0-9_]*@' "$ps1")"
[[ "$(tail -n 1 "$ps1")" == Invoke-NestworkInstaller ]] || fail "install.ps1: the call is not the last line"
! LC_ALL=C grep -q $'[^\t -~]' "$ps1" || fail "install.ps1 is not ASCII with LF"
# Golden: the here-string holds the elevated script byte for byte.
awk '/^    \$ElevatedScript = @'"'"'$/ { inside = 1; next } inside && /^'"'"'@$/ { exit } inside { print }' "$ps1" >"$tmp/elev-out.ps1"
cmp -s "$tmp/elev-out.ps1" "$elev" || fail "install.ps1 does not carry the elevated script unchanged"
here() { awk -v start="    \$$1 = @'" '$0 == start { inside = 1; next } inside && /^'"'"'@$/ { exit } inside { print }' "$ps1"; }
here RuleScript >"$tmp/rule-add-out.ps1"
here RuleRemove >"$tmp/rule-remove-out.ps1"
if ! cmp -s "$tmp/rule-add-out.ps1" "$tmp/rule-add.ps1" || ! cmp -s "$tmp/rule-remove-out.ps1" "$tmp/rule-remove.ps1"; then
    fail "install.ps1 does not carry the firewall rule scripts unchanged"
fi
# No test seam: the system-calls block is the template's, no file: base.
block() { awk '/# >>> system calls/ { inside = 1 } inside { print } /# <<< system calls/ { exit }' "$1"; }
[[ -n "$(block "$ps_template")" && "$(block "$ps1")" == "$(block "$ps_template")" ]] || fail "install.ps1 system-calls block differs from the template"
! grep -qiE 'file:|NWT_' "$ps1" || fail "install.ps1 has a test seam: $(grep -iE 'file:|NWT_' "$ps1")"
ok render_install_ps1_production_constants
ok render_install_ps1_carries_the_elevated_script_unchanged
ok render_install_ps1_carries_the_firewall_rule_scripts_unchanged

"$steps" render-install-ps1-test "file:///C:/nw test/srv/" "$ps_template" "$tmp/t.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$elev" "${rules[@]}" >/dev/null \
    || fail "render-install-ps1-test with a Windows file base"
grep -qxF "    \$BaseUrl = 'file:///C:/nw test/srv/'" "$tmp/t.ps1" || fail "test base not rendered"
for base in "https://example.com/x/" "file:///C:/it's/" "file:///C:/x" "http://x/"; do
    expect_fail render_install_ps1_test_base_only_file "not a file:/// directory URL" \
        "$steps" render-install-ps1-test "$base" "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$elev" "${rules[@]}"
done
sed "s/^\$MsiSha256 = .*/\$MsiSha256 = '$h2'/" "$elev" >"$tmp/elev-pin.ps1"
expect_fail render_install_ps1_needs_the_pin 'does not carry the ray-windows-x86_64.msi pin' \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$tmp/elev-pin.ps1" "${rules[@]}"
expect_fail render_install_ps1_needs_this_rayfish 'is not the elevated Rayfish' \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 v9.9.9 "$files" "$tmp/pins-win.txt" "$elev" "${rules[@]}"
{ cat "$elev"; echo "'@"; } >"$tmp/elev-end.ps1"
expect_fail render_install_ps1_here_string_end "would end the here-string" \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$tmp/elev-end.ps1" "${rules[@]}"
{ cat "$elev"; printf '# caf\xc3\xa9\n'; } >"$tmp/elev-utf8.ps1"
expect_fail render_install_ps1_ascii_only "other than printable ASCII" \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$tmp/elev-utf8.ps1" "${rules[@]}"
grep -v '^ray-windows' "$tmp/pins-win.txt" >"$tmp/pins-nowin.txt"
expect_fail render_install_ps1_needs_msi_pin 'no pin for ray-windows-x86_64.msi' \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-nowin.txt" "$elev" "${rules[@]}"
# The rule scripts must be L5's, whole.
sed '$d' "$tmp/rule-add.ps1" >"$tmp/rule-cut.ps1"
expect_fail render_install_ps1_rule_whole_block 'is not one & ' \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$elev" "$tmp/rule-cut.ps1" "$tmp/rule-remove.ps1"
sed 's/Nestwork-Mesh-In/Other-Rule/' "$tmp/rule-add.ps1" >"$tmp/rule-other.ps1"
expect_fail render_install_ps1_rule_is_l5s 'does not add the firewall rule Nestwork-Mesh-In' \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$elev" "$tmp/rule-other.ps1" "$tmp/rule-remove.ps1"
{ cat "$tmp/rule-remove.ps1"; echo 'Remove-NetFirewallRule -All'; } >"$tmp/unrule-two.ps1"
expect_fail render_install_ps1_unrule_one_line 'does not remove the firewall rule Nestwork-Mesh-In' \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$elev" "$tmp/rule-add.ps1" "$tmp/unrule-two.ps1"
{ sed '$d' "$tmp/rule-add.ps1"; echo "'@"; echo '}'; } >"$tmp/rule-end.ps1"
expect_fail render_install_ps1_rule_here_string_end "would end the here-string" \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$elev" "$tmp/rule-end.ps1" "$tmp/rule-remove.ps1"
mv "$files/nestwork-v1.2.3-windows-x86_64.zip" "$tmp/"
expect_fail render_install_ps1_needs_the_windows_archive 'want' \
    "$steps" render-install-ps1 "$ps_template" "$tmp/x.ps1" 1.2.3 "v$ray_ver" "$files" "$tmp/pins-win.txt" "$elev" "${rules[@]}"
mv "$tmp/nestwork-v1.2.3-windows-x86_64.zip" "$files/"
[[ ! -e "$tmp/x.ps1" ]] || fail "a refused render left a file"
ok render_install_ps1_refuses_bad_inputs

# --- package-release.sh: archive layout -----------------------------------------
pk="$root/scripts/package-release.sh"
printf '#!/bin/sh\necho nestwork\n' >"$tmp/nestwork"
echo '<html></html>' >"$tmp/notices.html"
make_app() {
    local app=$1/Nestwork.app
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$app/Contents/_CodeSignature"
    for f in Info.plist PkgInfo MacOS/Nestwork Resources/icon.icns _CodeSignature/CodeResources; do
        echo "$f" >"$app/Contents/$f"
    done
    echo "$app"
}
app=$(make_app "$tmp/app")

layout() { tar -tzf "$1" | LC_ALL=C sort | tr '\n' ' '; }
a=$("$pk" --platform linux-x86_64 --version 1.2.3 --cli "$tmp/nestwork" --notices "$tmp/notices.html" --out "$tmp/out")
[[ "$a" == "$tmp/out/nestwork-v1.2.3-linux-x86_64.tar.gz" ]] || fail "linux archive path $a"
[[ "$(layout "$a")" == "LICENSE-APACHE LICENSE-MIT THIRD-PARTY-LICENSES.html bin/ bin/nestwork " ]] \
    || fail "linux layout: $(layout "$a")"
mkdir "$tmp/x" && tar -xzf "$a" -C "$tmp/x"
[[ -x "$tmp/x/bin/nestwork" ]] || fail "bin/nestwork lost its exec bit"
cmp -s "$tmp/x/THIRD-PARTY-LICENSES.html" "$tmp/notices.html" || fail "notices not packed"
cmp -s "$tmp/x/LICENSE-MIT" "$root/LICENSE-MIT" || fail "LICENSE-MIT not packed"
ok archive_layout_linux

a=$("$pk" --platform macos-arm64 --version 1.2.3 --cli "$tmp/nestwork" --app "$app" --notices "$tmp/notices.html" --out "$tmp/out")
want="LICENSE-APACHE LICENSE-MIT Nestwork.app/ Nestwork.app/Contents/ Nestwork.app/Contents/Info.plist \
Nestwork.app/Contents/MacOS/ Nestwork.app/Contents/MacOS/Nestwork Nestwork.app/Contents/PkgInfo \
Nestwork.app/Contents/Resources/ Nestwork.app/Contents/Resources/icon.icns Nestwork.app/Contents/_CodeSignature/ \
Nestwork.app/Contents/_CodeSignature/CodeResources THIRD-PARTY-LICENSES.html bin/ bin/nestwork "
[[ "$(layout "$a")" == "$want" ]] || fail "macos layout: $(layout "$a")"
ok archive_layout_macos

echo extra >"$app/Contents/Resources/extra.txt"
expect_fail archive_layout_change_fails 'unexpected layout' \
    "$pk" --platform macos-x86_64 --version 1.2.3 --cli "$tmp/nestwork" --app "$app" --notices "$tmp/notices.html" --out "$tmp/out"
[[ ! -e "$tmp/out/nestwork-v1.2.3-macos-x86_64.tar.gz" ]] || fail "a bad archive was left behind"
rm "$app/Contents/Resources/extra.txt" "$app/Contents/PkgInfo"
expect_fail archive_layout_change_fails 'unexpected layout' \
    "$pk" --platform macos-x86_64 --version 1.2.3 --cli "$tmp/nestwork" --app "$app" --notices "$tmp/notices.html" --out "$tmp/out"
expect_fail archive_macos_needs_app 'needs --app' \
    "$pk" --platform macos-arm64 --version 1.2.3 --cli "$tmp/nestwork" --notices "$tmp/notices.html" --out "$tmp/out"
expect_fail archive_linux_has_no_app 'no app yet' \
    "$pk" --platform linux-aarch64 --version 1.2.3 --cli "$tmp/nestwork" --app "$app" --notices "$tmp/notices.html" --out "$tmp/out"
expect_fail archive_unknown_platform 'unknown platform' \
    "$pk" --platform windows-aarch64 --version 1.2.3 --cli "$tmp/nestwork" --notices "$tmp/notices.html" --out "$tmp/out"
expect_fail archive_windows_needs_app 'needs --app' \
    "$pk" --platform windows-x86_64 --version 1.2.3 --cli "$tmp/nestwork" --notices "$tmp/notices.html" --out "$tmp/out"
expect_fail archive_windows_app_is_the_exe 'no app exe' \
    "$pk" --platform windows-x86_64 --version 1.2.3 --cli "$tmp/nestwork" --app "$app" --notices "$tmp/notices.html" --out "$tmp/out"
ok archive_layout_change_fails

# The Windows zip: bsdtar writes and lists it (CI installs it on Linux).
bsdtar=''
for t in bsdtar tar; do
    if command -v "$t" >/dev/null && "$t" --version 2>/dev/null | grep bsdtar >/dev/null; then bsdtar=$(command -v "$t") && break; fi
done
if [[ -n "$bsdtar" ]]; then
    echo tray-app >"$tmp/nestwork-app.exe"
    a=$("$pk" --platform windows-x86_64 --version 1.2.3 --cli "$tmp/nestwork" --app "$tmp/nestwork-app.exe" --notices "$tmp/notices.html" --out "$tmp/out")
    [[ "$a" == "$tmp/out/nestwork-v1.2.3-windows-x86_64.zip" ]] || fail "windows archive path $a"
    [[ "$("$bsdtar" -tf "$a" | LC_ALL=C sort | tr '\n' ' ')" == "LICENSE-APACHE LICENSE-MIT THIRD-PARTY-LICENSES.html nestwork-app.exe nestwork.exe " ]] \
        || fail "windows layout: $("$bsdtar" -tf "$a" | tr '\n' ' ')"
    mkdir "$tmp/xw" && "$bsdtar" -xf "$a" -C "$tmp/xw"
    cmp -s "$tmp/xw/nestwork.exe" "$tmp/nestwork" || fail "nestwork.exe not packed"
    cmp -s "$tmp/xw/nestwork-app.exe" "$tmp/nestwork-app.exe" || fail "nestwork-app.exe not packed"
    cmp -s "$tmp/xw/LICENSE-APACHE" "$root/LICENSE-APACHE" || fail "LICENSE-APACHE not packed"
    ok archive_layout_windows
elif [[ "${NW_REQUIRE_BSDTAR:-}" == 1 ]]; then
    fail "archive_layout_windows: no bsdtar (NW_REQUIRE_BSDTAR=1)"
else
    echo "skip - archive_layout_windows: no bsdtar here (apt install libarchive-tools)"
fi

# --- .github/workflows/release.yml shape ------------------------------------------
wf="$root/.github/workflows/release.yml"
# "<job> <line>" for every line inside `jobs:`, job = the 2-space key above it.
job_lines() {
    awk '/^jobs:/ { in_jobs = 1; next } /^[^ #]/ { in_jobs = 0 }
         in_jobs && /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { job = $1; sub(":", "", job); next }
         in_jobs { print job " " $0 }' "$wf"
}
writers=$(job_lines | grep -E ':[[:space:]]*write' | awk '{ print $1 }' | sort -u)
[[ "$writers" == publish ]] || fail "jobs with write permissions: ${writers:-none}"
[[ "$(job_lines | grep -c -E '^publish +(contents|id-token|attestations): write')" == 3 ]] \
    || fail "publish permissions are not contents/id-token/attestations: write"
if ! grep -qE '^permissions:$' "$wf" \
    || [[ "$(awk '/^permissions:$/ { getline; print; exit }' "$wf")" != "  contents: read" ]]; then
    fail "workflow default permissions are not contents: read"
fi
! grep -qE 'write-all|permissions: write' "$wf" || fail "blanket write permission"
ok workflow_only_publish_writes

uses=$(grep -E '^\s*-?\s*uses:' "$wf")
bad=$(grep -vE 'uses: [A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40} # v[0-9.]+$' <<<"$uses" || true)
[[ -z "$bad" ]] || fail "actions not pinned to a commit SHA: $bad"
grep -qE '^    container: rust:[0-9.]+-bookworm@sha256:[0-9a-f]{64}$' "$wf" || fail "linux build image not pinned by digest"
ok workflow_actions_pinned

! grep -qiE 'actions/cache|rust-cache|sccache' "$wf" || fail "release workflow uses a cache"
ok workflow_no_cache

! grep -qE 'always\(\)|failure\(\)|cancelled\(\)|continue-on-error' "$wf" \
    || fail "a job runs after a failure (no draft may follow a failed build)"
[[ "$(job_lines | grep -E '^publish +needs:')" == "publish     needs: [verify, assemble]" ]] || fail "publish needs"
[[ "$(job_lines | grep -E '^assemble +needs:')" == "assemble     needs: [verify, build-macos, build-linux, build-windows]" ]] || fail "assemble needs"
# Captured once: `job_lines | grep -q` under pipefail fails when grep stops
# reading early and macOS awk reports the closed pipe.
jobs=$(job_lines)
for j in notices build-macos build-linux build-windows; do
    grep -qE "^$j +needs: \[?verify" <<<"$jobs" || fail "$j does not wait for verify"
done
[[ "$(job_lines | grep -E '^publish +if:')" == "publish     if: github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')" ]] \
    || fail "publish runs on more than tag pushes"
ok workflow_no_draft_after_failed_build
ok workflow_verify_before_any_build

echo "release-test.sh: $tests tests passed"
