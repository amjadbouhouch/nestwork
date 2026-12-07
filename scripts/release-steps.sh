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
#   archives <dir> <version>         <dir> holds exactly the four release archives
#   sums <dir>                       print SHA256SUMS for the files in <dir>
#   prepare-publish <tag>            delete draft releases of <tag>; fail if one is published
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
    sed -n '4,17p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

semver='(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)'
# Archive suffixes, one per build job (plan-xplat §2.1; Windows comes in X-W5).
platforms=(macos-arm64 macos-x86_64 linux-x86_64 linux-aarch64)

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

| Archive | For |
|---|---|
| \`nestwork-v$version-macos-arm64.tar.gz\` | macOS, Apple silicon: \`Nestwork.app\` + \`bin/nestwork\` |
| \`nestwork-v$version-macos-x86_64.tar.gz\` | macOS, Intel: \`Nestwork.app\` + \`bin/nestwork\` |
| \`nestwork-v$version-linux-x86_64.tar.gz\` | Linux x86_64: \`bin/nestwork\` (static, command line and engine) |
| \`nestwork-v$version-linux-aarch64.tar.gz\` | Linux aarch64: \`bin/nestwork\` (static, command line and engine) |

Check and unpack (\`sha256sum\` instead of \`shasum -a 256\` on Linux):

\`\`\`sh
shasum -a 256 -c SHA256SUMS --ignore-missing
gh attestation verify nestwork-v$version-<os>-<arch>.tar.gz --repo $repo
tar -xzf nestwork-v$version-<os>-<arch>.tar.gz
\`\`\`

Put \`bin/nestwork\` on your PATH. macOS: move \`Nestwork.app\` to \`/Applications\`
(docs/app-install.md). The app is signed ad hoc, not notarized: a browser download is
quarantined and Gatekeeper asks you to allow it (System Settings → Privacy & Security).

Nestwork needs Rayfish $rayfish (the menu bar app installs it on macOS).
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
    want=$(for p in "${platforms[@]}"; do echo "nestwork-v$version-$p.tar.gz"; done | LC_ALL=C sort)
    got=$(cd "$dir" && find . -mindepth 1 -maxdepth 1 | sed 's|^\./||' | LC_ALL=C sort)
    [[ "$got" == "$want" ]] || die "$dir holds $(echo "$got" | tr '\n' ' '), want $(echo "$want" | tr '\n' ' ')"
    echo "$dir holds the four archives"
}

sums() {
    local dir=$1 f
    local -a tool
    if command -v sha256sum >/dev/null; then tool=(sha256sum); else tool=(shasum -a 256); fi
    (
        cd "$dir"
        find . -mindepth 1 -maxdepth 1 -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort \
            | while IFS= read -r f; do "${tool[@]}" -- "$f"; done
    )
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
    *) usage ;;
esac
