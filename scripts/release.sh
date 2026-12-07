#!/usr/bin/env bash
# Cut a release (plan-xplat §2.1): scripts/release.sh X.Y.Z
#
# On a clean `main`, with no tag vX.Y.Z yet:
#   1. sets the root `[workspace.package] version` to X.Y.Z (every crate takes
#      it) and refreshes Cargo.lock with `cargo update -w`;
#   2. moves the CHANGELOG.md "## [Unreleased]" notes under
#      "## [X.Y.Z] - <UTC date>" and leaves an empty "## [Unreleased]" above;
#   3. commits "chore(release): vX.Y.Z" and makes the annotated tag vX.Y.Z.
# It never pushes: it prints the push command. Pushing the tag starts
# .github/workflows/release.yml, which checks the tag again (version, main,
# CHANGELOG, Rayfish pins against the published sidecars, CI) and makes a
# draft release. This script stays offline; the pin check needs the network
# and runs there.
# A failure before the commit restores Cargo.toml, Cargo.lock and CHANGELOG.md.
set -euo pipefail
cd "$(dirname "$0")/.."

die() {
    echo "release.sh: $*" >&2
    exit 1
}

if (($# != 1)); then
    echo "usage: scripts/release.sh X.Y.Z" >&2
    exit 2
fi
new=$1
# Three numbers, no leading zeros, no pre-release or build suffix: the app's
# CFBundleShortVersionString takes three integers (scripts/bundle-app.sh).
semver='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
if [[ ! "$new" =~ $semver ]]; then
    echo "release.sh: '$new' is not a release version X.Y.Z (three numbers, no leading zeros, no suffix)" >&2
    exit 2
fi
tag="v$new"

# --- Repository state --------------------------------------------------------
branch=$(git symbolic-ref --quiet --short HEAD) || die "HEAD is detached; check out main"
[[ "$branch" == main ]] || die "on branch '$branch'; releases are cut from main"
[[ -z "$(git status --porcelain --untracked-files=all)" ]] \
    || die "the working tree is not clean; commit or remove the changes first"
if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
    die "tag $tag already exists"
fi
git ls-files --error-unmatch Cargo.toml Cargo.lock CHANGELOG.md >/dev/null 2>&1 \
    || die "Cargo.toml, Cargo.lock and CHANGELOG.md must all be tracked"

# --- Version -----------------------------------------------------------------
# Every workspace package's version, one per line (cargo's JSON is one line;
# with --no-deps only packages carry a "version" string).
workspace_versions() {
    cargo metadata --no-deps --format-version 1 --offline \
        | grep -o '"version":"[^"]*"' | sed 's/^"version":"//; s/"$//' | sort -u
}
cur=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml)
[[ "$cur" =~ $semver ]] || die "cannot read [workspace.package] version from Cargo.toml (got '$cur')"
[[ "$(workspace_versions)" == "$cur" ]] \
    || die "not every workspace crate is at $cur (each must use version.workspace = true)"
IFS=. read -r c1 c2 c3 <<<"$cur"
IFS=. read -r n1 n2 n3 <<<"$new"
# The workspace starts at its first release version (0.1.0), so the first
# release keeps it: the same version is allowed while no release tag exists.
# The tag and CHANGELOG-section checks above still apply.
if ! ((n1 > c1 || (n1 == c1 && (n2 > c2 || (n2 == c2 && n3 > c3))))); then
    if [[ "$new" != "$cur" || -n "$(git tag --list 'v*')" ]]; then
        die "$new is not newer than the current version $cur"
    fi
fi

# --- CHANGELOG ---------------------------------------------------------------
[[ "$(grep -c '^## \[Unreleased\][[:space:]]*$' CHANGELOG.md)" == 1 ]] \
    || die "CHANGELOG.md needs exactly one '## [Unreleased]' heading"
if grep -q "^## \[$new\]" CHANGELOG.md; then
    die "CHANGELOG.md already has a section for $new"
fi
# Lines between "## [Unreleased]" and the next "## " heading: at least one
# must say something.
unreleased_has_notes=$(awk '
    /^## / { inside = ($0 ~ /^## \[Unreleased\][[:space:]]*$/); next }
    inside && NF { found = 1 }
    END { print found ? "yes" : "no" }' CHANGELOG.md)
[[ "$unreleased_has_notes" == yes ]] || die "CHANGELOG.md: nothing under '## [Unreleased]' to release"

date=$(date -u +%Y-%m-%d)

# --- Edit, check, commit, tag --------------------------------------------------
committed=no
restore() {
    local rc=$?
    rm -f Cargo.toml.release-tmp CHANGELOG.md.release-tmp
    if [[ "$committed" == no && $rc -ne 0 ]]; then
        git checkout --quiet HEAD -- Cargo.toml Cargo.lock CHANGELOG.md || true
        echo "release.sh: stopped; Cargo.toml, Cargo.lock and CHANGELOG.md are restored" >&2
    fi
}
trap restore EXIT

awk -v new="$new" '
    /^\[/ { section = $0 }
    section == "[workspace.package]" && /^version *= *"/ && !done {
        print "version = \"" new "\""; done = 1; next
    }
    { print }
    END { if (!done) exit 1 }' Cargo.toml >Cargo.toml.release-tmp \
    || die "no version line in [workspace.package]"
mv Cargo.toml.release-tmp Cargo.toml

echo "==> cargo update -w (Cargo.lock: workspace crates at $new)"
cargo update -w
[[ "$(workspace_versions)" == "$new" ]] || die "workspace crates are not all at $new after the bump"

awk -v heading="## [$new] - $date" '
    /^## \[Unreleased\][[:space:]]*$/ && !done { print; print ""; print heading; done = 1; next }
    { print }' CHANGELOG.md >CHANGELOG.md.release-tmp
mv CHANGELOG.md.release-tmp CHANGELOG.md

git add -- Cargo.toml Cargo.lock CHANGELOG.md
if git status --porcelain --untracked-files=all | grep -qv '^M  '; then
    die "unexpected changes besides Cargo.toml, Cargo.lock and CHANGELOG.md"
fi
git commit --quiet -m "chore(release): $tag"
committed=yes
git tag -a "$tag" -m "Nestwork $tag"

echo "==> $(git log -1 --format='%h %s') and annotated tag $tag"
echo "Nothing is pushed. To start the release workflow (it makes a draft release):"
echo "  git push --atomic origin main $tag"
echo "To undo before pushing:"
echo "  git tag -d $tag && git reset --keep HEAD~1"
