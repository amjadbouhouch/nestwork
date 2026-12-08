#!/usr/bin/env bash
# The checks and file steps of .github/workflows/release.yml, one subcommand
# each, so scripts/release-test.sh can run them offline in a temp repo.
#
#   workspace-version                print the one [workspace.package] version
#   version <tag>                    <tag> must be v<workspace version>; print the version
#   on-main <tag> <main-ref>         <tag> is annotated, is HEAD, and is on <main-ref>
#   changelog <version> [--or-unreleased]
#                                    CHANGELOG.md has a non-empty "## [<version>]" section
#   notes <version> <rayfish-tag> <owner/repo> [--or-unreleased]
#                                    print the release notes (CHANGELOG section + install)
#   rayfish-tag                      read `cargo metadata` JSON on stdin; print ray-proto's tag
#   pins <pins-file> <base-url>      every "name sha256" line equals <base-url>/<name>.sha256
#   ci-green <sha>                   wait until a ci.yml run for <sha> succeeded (gh api)
#   archives <dir> <version>         <dir> holds exactly the five release archives
#   sums <dir>                       print SHA256SUMS for the files in <dir>
#   prepare-publish <tag>            delete draft releases of <tag>; fail if one is published
#   render-install <template> <out> <version> <rayfish-tag> <archives-dir> <pins-file> <root-script>
#                                    write install.sh from scripts/install.sh.in: the version,
#                                    the release URL, the SHA-256 of each archive in
#                                    <archives-dir>, the Rayfish pins and the macOS root script
#   render-install-test <file-url> <apps-dir> <tty> <template> <out> <version> ...
#                                    the same for tests: archives from a file:// directory,
#                                    the app folder and the confirmation tty replaced
#   render-install-ps1 <template> <out> <version> <rayfish-tag> <archives-dir> <pins-file> <elevated-script>
#                      <rule-script> <rule-remove>
#                                    write install.ps1 from scripts/install.ps1.in: the version,
#                                    the release URL, the SHA-256 of the Windows archive, the
#                                    elevated Rayfish script (checked against the pins) and the
#                                    Windows Firewall rule scripts (nest-core host_fw)
#   render-install-ps1-test <file-url> <template> <out> <version> ...
#                                    the same for tests: archives from a file:/// directory
#
# --or-unreleased (dry runs only): use the "## [Unreleased]" section when the
# version has none yet. ci-green and prepare-publish need GITHUB_REPOSITORY
# and a token for `gh` (GH_TOKEN).
set -euo pipefail
cd "$(dirname "$0")/.."

die() {
    echo "release-steps.sh: $*" >&2
    exit 1
}

usage() {
    sed -n '4,30p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

semver='(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)'
# Archive suffixes, one per build job (plan-xplat §2.1); archive_name adds
# the extension (.zip on Windows, else .tar.gz).
platforms=(macos-arm64 macos-x86_64 linux-x86_64 linux-aarch64 windows-x86_64)
# Where install.sh downloads archives from: <this>v<version>/<archive>. The
# production render accepts nothing else.
install_base='https://github.com/amjadbouhouch/nestwork/releases/download/'

# archive_name <version> <platform>
archive_name() {
    case $2 in
        windows-*) echo "nestwork-v$1-$2.zip" ;;
        *) echo "nestwork-v$1-$2.tar.gz" ;;
    esac
}

workspace_version() {
    local versions
    # --no-deps JSON is one line; only packages carry a "version" string.
    versions=$(cargo metadata --no-deps --format-version 1 --locked \
        | grep -o '"version":"[^"]*"' | sed 's/^"version":"//; s/"$//' | sort -u || true)
    [[ -n "$versions" && "$versions" != *$'\n'* ]] \
        || die "workspace crates do not share one version: $(echo "$versions" | tr '\n' ' ')"
    [[ "$versions" =~ ^$semver$ ]] || die "workspace version '$versions' is not X.Y.Z"
    echo "$versions"
}

check_version() {
    local tag=$1 version
    [[ "$tag" =~ ^v$semver$ ]] || die "tag '$tag' is not vX.Y.Z"
    version=$(workspace_version)
    [[ "$tag" == "v$version" ]] || die "tag $tag does not match the workspace version $version (Cargo.toml)"
    echo "$version"
}

check_on_main() {
    local tag=$1 main=$2 commit
    [[ "$tag" =~ ^v$semver$ ]] || die "tag '$tag' is not vX.Y.Z"
    [[ "$(git cat-file -t "refs/tags/$tag" 2>/dev/null)" == tag ]] \
        || die "$tag is not an annotated tag (scripts/release.sh makes one)"
    commit=$(git rev-parse --verify "refs/tags/$tag^{commit}")
    [[ "$commit" == "$(git rev-parse --verify HEAD)" ]] || die "$tag does not point at the checked-out commit"
    git merge-base --is-ancestor "$commit" "$main" || die "$tag ($commit) is not on $main"
    echo "$tag is annotated and on $main"
}

# Body of "## [<version>]" (or of "## [Unreleased]" with --or-unreleased when
# the version has no section), without leading/trailing blank lines.
changelog_section() {
    local version=$1 fallback=${2:-} body
    body=$(awk -v want="## [$version]" '
        /^## / { inside = (index($0, want) == 1 && (length($0) == length(want) || substr($0, length(want) + 1, 1) == " ")); next }
        inside { print }' CHANGELOG.md)
    if [[ -z "${body//[[:space:]]/}" && "$fallback" == --or-unreleased ]]; then
        echo "release-steps.sh: dry run: no '## [$version]' section; using '## [Unreleased]'" >&2
        body=$(changelog_section Unreleased)
    fi
    [[ -n "${body//[[:space:]]/}" ]] || die "CHANGELOG.md has no '## [$version]' section with notes"
    # Trim blank lines at both ends.
    printf '%s\n' "$body" | awk 'NF { started = 1 } started' \
        | awk '{ lines[NR] = $0 } NF { last = NR } END { for (i = 1; i <= last; i++) print lines[i] }'
}

notes() {
    local version=$1 rayfish=$2 repo=$3 fallback=${4:-}
    [[ "$rayfish" =~ ^v$semver$ ]] || die "bad Rayfish tag '$rayfish'"
    [[ "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]] || die "bad repository '$repo'"
    changelog_section "$version" "$fallback"
    cat <<EOF

## Install

macOS and Linux, for your user (no sudo):

\`\`\`sh
curl -fsSL https://github.com/$repo/releases/latest/download/install.sh | sh
\`\`\`

This version exactly (\`install.sh\` installs only v$version and checks each download against the
SHA-256 it carries):

\`\`\`sh
curl -fsSL https://github.com/$repo/releases/download/v$version/install.sh | sh
\`\`\`

Options go after \`sh -s --\`: \`--cli-only\`, \`--modify-path\`, \`--with-rayfish\`, \`--no-start\`,
\`--uninstall\` (add \`--purge\` to delete \`~/.nestwork\` too). Upgrade: run the one-liner again.
Downgrade: the pinned one-liner of the older release. Details:
[docs/install.md](https://github.com/$repo/blob/v$version/docs/install.md).

Windows x64 (Windows on ARM64 runs the x64 build), for your user (no administrator rights), in
PowerShell:

\`\`\`powershell
irm https://github.com/$repo/releases/latest/download/install.ps1 | iex
\`\`\`

This version exactly: \`irm https://github.com/$repo/releases/download/v$version/install.ps1 | iex\`.
It installs \`nestwork.exe\` into \`%LOCALAPPDATA%\Programs\Nestwork\` and adds that folder to your user
PATH. Options are switches, \`& ([scriptblock]::Create((irm <url>))) -WithRayfish\`, or environment
variables set before the one-liner: \`-WithRayfish\` (\`\$env:NESTWORK_WITH_RAYFISH='1'\`, x64 only)
also installs Rayfish after one Windows administrator prompt, \`-Uninstall\` (\`\$env:NESTWORK_UNINSTALL='1'\`)
removes Nestwork, and \`-Purge\` (\`\$env:NESTWORK_PURGE='1'\`) with it also deletes
\`%USERPROFILE%\.nestwork\` after asking (\`-Yes\`, \`\$env:NESTWORK_YES='1'\`, skips the question).

Check a download before you run or unpack it (\`sha256sum\` instead of \`shasum -a 256\` on Linux):

\`\`\`sh
gh attestation verify install.sh --repo $repo
gh attestation verify install.ps1 --repo $repo
gh attestation verify nestwork-v$version-<os>-<arch>.tar.gz --repo $repo
shasum -a 256 -c SHA256SUMS --ignore-missing
\`\`\`

| Archive | For |
|---|---|
| \`nestwork-v$version-macos-arm64.tar.gz\` | macOS, Apple silicon: \`Nestwork.app\` + \`bin/nestwork\` |
| \`nestwork-v$version-macos-x86_64.tar.gz\` | macOS, Intel: \`Nestwork.app\` + \`bin/nestwork\` |
| \`nestwork-v$version-linux-x86_64.tar.gz\` | Linux x86_64: \`bin/nestwork\` (static, command line and engine) |
| \`nestwork-v$version-linux-aarch64.tar.gz\` | Linux aarch64: \`bin/nestwork\` (static, command line and engine) |
| \`nestwork-v$version-windows-x86_64.zip\` | Windows x64: \`nestwork.exe\` (command line and engine) |

The app is signed ad hoc, not notarized. \`install.sh\` downloads with curl, which sets no
quarantine flag; a tarball downloaded in a browser is quarantined, and Gatekeeper asks you to allow
the app (System Settings → Privacy & Security).

Nestwork needs Rayfish $rayfish. The menu bar app installs it on macOS, and so does
\`install.sh --with-rayfish\` (one sudo prompt); on Linux \`--with-rayfish\` prints the pinned steps;
on Windows x64 \`install.ps1 -WithRayfish\` installs it (one Windows administrator prompt).
Third-party licenses: \`THIRD-PARTY-LICENSES.html\` in every archive.
EOF
}

# `cargo metadata` JSON (stdin) → the git tag ray-proto is pinned to.
rayfish_tag() {
    local tag
    tag=$(grep -o '"source":"git+https://github.com/rayfish/rayfish?tag=v[0-9.]*#' \
        | sed 's/.*?tag=//; s/#$//' | sort -u || true)
    [[ "$tag" =~ ^v$semver$ ]] || die "cannot find one ray-proto git tag in cargo metadata (got '$tag')"
    echo "$tag"
}

check_pins() {
    local file=$1 base=$2 name sha extra sidecar got got_name count=0
    [[ -f "$file" ]] || die "no pins file $file"
    while read -r name sha extra || [[ -n "${name:-}" ]]; do
        [[ -z "$name" ]] && continue
        [[ -z "$extra" && "$name" =~ ^ray-[a-z0-9_.-]+$ && "$sha" =~ ^[0-9a-f]{64}$ ]] \
            || die "malformed pin line: $name $sha $extra"
        sidecar=$(curl -fsSL --proto '=https,file' --proto-redir '=https' --max-time 60 --retry 3 \
            "$base/$name.sha256") \
            || die "cannot fetch $base/$name.sha256"
        # The Windows MSI sidecar ends in CRLF (ray-windows-x86_64.msi.sha256, v0.5.21).
        sidecar=${sidecar//$'\r'/}
        read -r got got_name _ <<<"$sidecar"
        got=$(printf '%s' "$got" | tr 'A-F' 'a-f')
        got_name=${got_name#\*}
        [[ "$got_name" == "$name" ]] || die "$name.sha256 names '$got_name', not $name"
        [[ "$got" == "$sha" ]] || die "pinned SHA-256 of $name differs from the published sidecar ($got)"
        echo "ok $name"
        count=$((count + 1))
    done <"$file"
    ((count > 0)) || die "no pins in $file"
}

ci_green() {
    local sha=$1 repo=${GITHUB_REPOSITORY:-} wait=${CI_WAIT_SECONDS:-4500} poll=${CI_POLL_SECONDS:-30}
    local deadline runs
    [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || die "bad commit '$sha'"
    [[ -n "$repo" ]] || die "GITHUB_REPOSITORY is not set"
    deadline=$((SECONDS + wait))
    while :; do
        runs=$(gh api "repos/$repo/actions/workflows/ci.yml/runs?head_sha=$sha&per_page=100" \
            --jq '.workflow_runs[] | "\(.status) \(.conclusion // "none")"') \
            || die "cannot read the CI runs of $sha"
        if grep -qx 'completed success' <<<"$runs"; then
            echo "CI (ci.yml) passed for $sha"
            return 0
        fi
        if [[ -n "$runs" ]] && ! grep -qv '^completed ' <<<"$runs"; then
            die "CI (ci.yml) for $sha finished without success: $(tr '\n' ',' <<<"$runs")"
        fi
        ((SECONDS < deadline)) || die "no successful CI (ci.yml) run for $sha after ${wait}s"
        echo "waiting for CI (ci.yml) on $sha: ${runs:-no run yet}" | tr '\n' ' '
        echo
        sleep "$poll"
    done
}

check_archives() {
    local dir=$1 version=$2 want got p
    [[ "$version" =~ ^$semver$ ]] || die "bad version '$version'"
    want=$(for p in "${platforms[@]}"; do archive_name "$version" "$p"; done | LC_ALL=C sort)
    got=$(cd "$dir" && find . -mindepth 1 -maxdepth 1 | sed 's|^\./||' | LC_ALL=C sort)
    [[ "$got" == "$want" ]] || die "$dir holds $(echo "$got" | tr '\n' ' '), want $(echo "$want" | tr '\n' ' ')"
    echo "$dir holds the five archives"
}

sha256_tool() {
    if command -v sha256sum >/dev/null; then echo sha256sum; else echo shasum -a 256; fi
}

sums() {
    local dir=$1 f
    local -a tool
    read -r -a tool <<<"$(sha256_tool)"
    (
        cd "$dir"
        find . -mindepth 1 -maxdepth 1 -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort \
            | while IFS= read -r f; do "${tool[@]}" -- "$f"; done
    )
}

# render_install <base-url> <curl --proto> <apps-dir> <tty> <template> <out>
#   <version> <rayfish-tag> <archives-dir> <pins-file> <root-script>
# Every value is checked before it goes between single quotes in install.sh;
# the root script goes in verbatim, inside a quoted here-document.
render_install() {
    local base=$1 proto=$2 apps=$3 tty=$4 template=$5 out=$6 version=$7 rayfish=$8 dir=$9
    local pins=${10} root=${11} marker=@MACOS_ROOT_SCRIPT@
    local text script p f sum name sha extra want aarch64_pin='' x86_64_pin=''
    local -a tool
    read -r -a tool <<<"$(sha256_tool)"
    [[ "$version" =~ ^$semver$ ]] || die "bad version '$version'"
    [[ "$rayfish" =~ ^v$semver$ ]] || die "bad Rayfish tag '$rayfish'"
    [[ -f "$template" ]] || die "no template $template"
    [[ -f "$pins" ]] || die "no pins file $pins"
    [[ -f "$root" ]] || die "no root script $root"
    check_archives "$dir" "$version" >/dev/null
    [[ "$(grep -cx -- "$marker" "$template")" == 1 ]] || die "$template needs exactly one $marker line"

    # bash >= 5.2 expands & in a ${x//p/r} replacement; no value below holds
    # one, and this keeps it literal anyway.
    shopt -u patsub_replacement 2>/dev/null || true
    text=$(<"$template")
    text=${text//@VERSION@/$version}
    text=${text//@BASE_URL@/$base}
    text=${text//@PROTO@/$proto}
    text=${text//@SYSTEM_APPS@/$apps}
    text=${text//@TTY@/$tty}
    text=${text//@RAYFISH_VERSION@/${rayfish#v}}
    for p in "${platforms[@]}"; do
        [[ "$p" != windows-* ]] || continue
        f="$dir/$(archive_name "$version" "$p")"
        sum=$("${tool[@]}" "$f") || die "cannot hash $f"
        sum=${sum%% *}
        [[ "$sum" =~ ^[0-9a-f]{64}$ ]] || die "bad SHA-256 for $f"
        p=$(tr '[:lower:]-' '[:upper:]_' <<<"$p")
        text=${text//@SHA256_$p@/$sum}
    done

    while read -r name sha extra || [[ -n "${name:-}" ]]; do
        [[ -z "$name" ]] && continue
        [[ -z "$extra" && "$name" =~ ^ray-[a-z0-9_.-]+$ && "$sha" =~ ^[0-9a-f]{64}$ ]] \
            || die "malformed pin line: $name $sha $extra"
        case $name in
            ray-macos-aarch64) aarch64_pin=$sha ;;
            ray-macos-x86_64) x86_64_pin=$sha ;;
        esac
    done <"$pins"
    for want in ray-macos-aarch64 ray-macos-x86_64 ray-linux-x86_64 ray-linux-aarch64 \
        ray-linux-x86_64-musl ray-linux-aarch64-musl; do
        grep -q "^$want " "$pins" || die "$pins has no pin for $want"
    done
    text=${text//@RAYFISH_PINS@/$(<"$pins")}
    [[ "$(grep -o '@[A-Z0-9_]*@' <<<"$text" | sort -u)" == "$marker" ]] \
        || die "$template: placeholders left after rendering: $(grep -o '@[A-Z0-9_]*@' <<<"$text" | sort -u | tr '\n' ' ')"

    # The root script must be the app's script for these pins and this Rayfish.
    script=$(<"$root")
    [[ "$script" == '#!/bin/sh'$'\n'* ]] || die "$root does not start with #!/bin/sh"
    grep -qx "RAY_VERSION='${rayfish#v}'" "$root" || die "$root is not for Rayfish $rayfish"
    grep -qx "SHA256_AARCH64='$aarch64_pin'" "$root" || die "$root does not carry the ray-macos-aarch64 pin"
    grep -qx "SHA256_X86_64='$x86_64_pin'" "$root" || die "$root does not carry the ray-macos-x86_64 pin"
    ! grep -q NESTWORK_ROOT_SCRIPT_END "$root" || die "$root contains the here-document end marker"

    f=$(mktemp "$out.XXXXXX")
    printf '%s\n%s\n%s\n' "${text%%$'\n'"$marker"$'\n'*}" "$script" "${text#*$'\n'"$marker"$'\n'}" >"$f"
    if ! sh -n "$f"; then
        rm -f -- "$f"
        die "the rendered install.sh does not parse"
    fi
    chmod 0644 "$f"
    mv -f -- "$f" "$out"
    echo "$out: install.sh for v$version"
}

# render_install_ps1 <base-url> <template> <out> <version> <rayfish-tag>
#   <archives-dir> <pins-file> <elevated-script> <rule-script> <rule-remove>
# Every value is checked before it goes between single quotes in install.ps1;
# the elevated script (nest-ui WINDOWS_SCRIPT) and the firewall rule scripts
# (nest-core host_fw::WINDOWS_RULE_SCRIPT, WINDOWS_RULE_REMOVE) go in
# verbatim, each inside a single-quoted here-string; the elevated script must
# carry this Rayfish and its MSI pin.
render_install_ps1() {
    local base=$1 template=$2 out=$3 version=$4 rayfish=$5 dir=$6 pins=$7 script=$8 rule=$9 unrule=${10}
    local text body f sum name sha extra msi_pin='' left m
    local -a tool markers=(@WINDOWS_ELEVATED_SCRIPT@ @WINDOWS_RULE_SCRIPT@ @WINDOWS_RULE_REMOVE@)
    read -r -a tool <<<"$(sha256_tool)"
    [[ "$version" =~ ^$semver$ ]] || die "bad version '$version'"
    [[ "$rayfish" =~ ^v$semver$ ]] || die "bad Rayfish tag '$rayfish'"
    [[ -f "$template" ]] || die "no template $template"
    [[ -f "$pins" ]] || die "no pins file $pins"
    [[ -f "$script" ]] || die "no elevated script $script"
    [[ -f "$rule" ]] || die "no firewall rule script $rule"
    [[ -f "$unrule" ]] || die "no firewall rule removal script $unrule"
    check_archives "$dir" "$version" >/dev/null
    for m in "${markers[@]}"; do
        [[ "$(grep -cx -- "$m" "$template")" == 1 ]] || die "$template needs exactly one $m line"
    done
    # Windows PowerShell reads a file without a BOM, and irm a download without
    # a charset, as ANSI: ASCII only, and LF (no CR) as in the repository.
    for f in "$template" "$script" "$rule" "$unrule"; do
        ! LC_ALL=C grep -q $'[^\t -~]' "$f" || die "$f has a character other than printable ASCII, tab and LF"
    done
    for f in "$script" "$rule" "$unrule"; do
        ! grep -q "^'@" "$f" || die "$f has a line starting with '@ (it would end the here-string)"
    done

    shopt -u patsub_replacement 2>/dev/null || true
    text=$(<"$template")
    text=${text//@VERSION@/$version}
    text=${text//@BASE_URL@/$base}
    text=${text//@RAYFISH_VERSION@/${rayfish#v}}
    f="$dir/$(archive_name "$version" windows-x86_64)"
    sum=$("${tool[@]}" "$f") || die "cannot hash $f"
    sum=${sum%% *}
    [[ "$sum" =~ ^[0-9a-f]{64}$ ]] || die "bad SHA-256 for $f"
    text=${text//@SHA256_WINDOWS_X86_64@/$sum}
    while read -r name sha extra || [[ -n "${name:-}" ]]; do
        [[ -z "$name" ]] && continue
        [[ -z "$extra" && "$name" =~ ^ray-[a-z0-9_.-]+$ && "$sha" =~ ^[0-9a-f]{64}$ ]] \
            || die "malformed pin line: $name $sha $extra"
        [[ "$name" != ray-windows-x86_64.msi ]] || msi_pin=$sha
    done <"$pins"
    [[ -n "$msi_pin" ]] || die "$pins has no pin for ray-windows-x86_64.msi"
    left=$(grep -o '@[A-Z0-9_]*@' <<<"$text" | sort -u || true)
    [[ "$left" == "$(printf '%s\n' "${markers[@]}" | sort -u)" ]] \
        || die "$template: placeholders left after rendering: $(tr '\n' ' ' <<<"$left")"

    # The elevated script must be nest-ui's for this Rayfish and this pin.
    body=$(<"$script")
    [[ "$body" == "# Nestwork: install, update or start Rayfish ${rayfish#v} on Windows x64,"* ]] \
        || die "$script is not the elevated Rayfish $rayfish script"
    grep -qxF "\$RayVersion = '${rayfish#v}'" "$script" || die "$script is not for Rayfish $rayfish"
    grep -qxF "\$MsiUrl = 'https://github.com/rayfish/rayfish/releases/download/$rayfish/ray-windows-x86_64.msi'" "$script" \
        || die "$script does not download the $rayfish MSI"
    grep -qxF "\$MsiSha256 = '$msi_pin'" "$script" || die "$script does not carry the ray-windows-x86_64.msi pin"
    # The rule scripts must be L5's: one `& { ... }` block that adds the rule
    # Nestwork-Mesh-In, and one line that removes it.
    [[ "$(head -n 1 "$rule")" == '& {' && "$(tail -n 1 "$rule")" == '}' ]] \
        || die "$rule is not one & { ... } block"
    # shellcheck disable=SC2016 # $name is PowerShell text, matched literally
    if ! grep -qF "\$name = 'Nestwork-Mesh-In'" "$rule" || ! grep -qF 'New-NetFirewallRule -Name $name' "$rule"; then
        die "$rule does not add the firewall rule Nestwork-Mesh-In"
    fi
    if [[ "$(wc -l <"$unrule")" -ne 1 ]] \
        || ! grep -qE "^Get-NetFirewallRule -Name 'Nestwork-Mesh-In' .*\| Remove-NetFirewallRule\$" "$unrule"; then
        die "$unrule does not remove the firewall rule Nestwork-Mesh-In"
    fi
    for f in "$script" "$rule" "$unrule"; do
        ! grep -q '@[A-Z0-9_]*@' "$f" || die "$f holds a placeholder"
    done

    for m in "${markers[@]}"; do
        case "$m" in
            @WINDOWS_ELEVATED_SCRIPT@) body=$(<"$script") ;;
            @WINDOWS_RULE_SCRIPT@) body=$(<"$rule") ;;
            *) body=$(<"$unrule") ;;
        esac
        text="${text%%$'\n'"$m"$'\n'*}"$'\n'"$body"$'\n'"${text#*$'\n'"$m"$'\n'}"
    done
    f=$(mktemp "$out.XXXXXX")
    printf '%s\n' "$text" >"$f"
    chmod 0644 "$f"
    mv -f -- "$f" "$out"
    echo "$out: install.ps1 for v$version"
}

prepare_publish() {
    local tag=$1 repo=${GITHUB_REPOSITORY:-} found id draft
    [[ "$tag" =~ ^v$semver$ ]] || die "tag '$tag' is not vX.Y.Z"
    [[ -n "$repo" ]] || die "GITHUB_REPOSITORY is not set"
    # Drafts have no tag ref yet, so list every release (the API returns drafts
    # to writers) and match tag_name.
    found=$(gh api --paginate "repos/$repo/releases?per_page=100" \
        --jq ".[] | select(.tag_name == \"$tag\") | \"\(.id) \(.draft)\"") \
        || die "cannot list the releases of $repo"
    while read -r id draft; do
        [[ -z "$id" ]] && continue
        [[ "$id" =~ ^[0-9]+$ ]] || die "bad release id '$id'"
        [[ "$draft" == true ]] || die "release $tag is already published; it is never replaced (cut a new version)"
    done <<<"$found"
    while read -r id _; do
        [[ -z "$id" ]] && continue
        echo "deleting the earlier draft release $id of $tag"
        gh api -X DELETE "repos/$repo/releases/$id" >/dev/null || die "cannot delete draft $id"
    done <<<"$found"
}

(($# >= 1)) || usage
cmd=$1
shift
case "$cmd" in
    workspace-version) (($# == 0)) || usage; workspace_version ;;
    version) (($# == 1)) || usage; check_version "$1" ;;
    on-main) (($# == 2)) || usage; check_on_main "$1" "$2" ;;
    changelog) (($# == 1 || $# == 2)) || usage; changelog_section "$@" >/dev/null && echo "CHANGELOG.md: section for $1 found" ;;
    notes) (($# == 3 || $# == 4)) || usage; notes "$@" ;;
    rayfish-tag) (($# == 0)) || usage; rayfish_tag ;;
    pins) (($# == 2)) || usage; check_pins "$1" "$2" ;;
    ci-green) (($# == 1)) || usage; ci_green "$1" ;;
    archives) (($# == 2)) || usage; check_archives "$1" "$2" ;;
    sums) (($# == 1)) || usage; sums "$1" ;;
    prepare-publish) (($# == 1)) || usage; prepare_publish "$1" ;;
    render-install)
        (($# == 7)) || usage
        render_install "$install_base" '=https' /Applications /dev/tty "$@"
        ;;
    render-install-test)
        (($# == 10)) || usage
        # Tests only: archives from a local directory, never an http(s) URL.
        [[ "$1" =~ ^file:///[A-Za-z0-9._/-]+/$ ]] || die "test base '$1' is not a file:/// directory URL ending in /"
        [[ "$2" =~ ^/[A-Za-z0-9._/\ -]+$ && "$3" =~ ^/[A-Za-z0-9._/\ -]+$ ]] || die "bad test apps dir or tty path"
        render_install "$1" '=file' "$2" "$3" "${@:4}"
        ;;
    render-install-ps1)
        (($# == 9)) || usage
        render_install_ps1 "$install_base" "$@"
        ;;
    render-install-ps1-test)
        (($# == 10)) || usage
        # Tests only: archives from a local directory (a Windows drive path
        # or a Unix path), never an http(s) URL; no quote can reach the file.
        [[ "$1" =~ ^file:///([A-Za-z]:/)?[A-Za-z0-9._/~\ -]+/$ ]] || die "test base '$1' is not a file:/// directory URL ending in /"
        render_install_ps1 "$@"
        ;;
    *) usage ;;
esac
