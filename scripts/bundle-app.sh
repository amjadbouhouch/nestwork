#!/usr/bin/env bash
# Build Nestwork.app: release build of nest-app, bundle assembled by hand (no
# tauri-cli, no npm), ad-hoc signed (own Macs only, plan §10).
# Result: <cargo target dir>/bundle/Nestwork.app. Running it again replaces it.
# Installs nothing and needs no sudo; docs/app-install.md says what comes next.
#
#   scripts/bundle-app.sh [--target <triple>] [--out <dir>]
#
# --target aarch64-apple-darwin | x86_64-apple-darwin: build for that Mac
#   instead of this one (the release workflow cross-builds x86_64 on arm64;
#   `rustup target add <triple>` first). Default: this Mac's architecture.
# --out <dir>: put Nestwork.app in <dir> (created if missing) instead of
#   <cargo target dir>/bundle.
set -euo pipefail

usage() {
    echo "usage: scripts/bundle-app.sh [--target aarch64-apple-darwin|x86_64-apple-darwin] [--out <dir>]"
}

die() {
    echo "bundle-app.sh: $*" >&2
    exit 1
}

target=""
out=""
while (($# > 0)); do
    case "$1" in
        --target)
            (($# >= 2)) || { usage >&2; exit 2; }
            target=$2
            shift 2
            ;;
        --out)
            (($# >= 2)) || { usage >&2; exit 2; }
            out=$2
            shift 2
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            exit 2
            ;;
    esac
done
case "$target" in
    "") lipo_arch="" ;;
    aarch64-apple-darwin) lipo_arch=arm64 ;;
    x86_64-apple-darwin) lipo_arch=x86_64 ;;
    *)
        usage >&2
        exit 2
        ;;
esac
if [[ -n "$out" ]]; then
    # Relative to where the script was started, before the cd below.
    [[ "$out" == /* ]] || out="$PWD/$out"
fi

cd "$(dirname "$0")/.."

if [[ "$(uname -s)" != Darwin ]]; then
    echo "bundle-app.sh: Nestwork.app is macOS only; nothing to do on $(uname -s)" >&2
    exit 2
fi

crate=crates/nest-app
bundle_id=app.nestwork.Nestwork
# The bundle's executable. Never a cargo bin name (AGENTS.md: on case-insensitive
# APFS `Nestwork` is the same file as nest-cli's `nestwork`).
exe_name=Nestwork

# Version: nest-app takes the workspace version.
grep -qx 'version.workspace = true' "$crate/Cargo.toml" \
    || die "$crate/Cargo.toml no longer uses the workspace version"
version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml)
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "cannot read the workspace version (got '$version')"

# Fields that must agree with tauri.conf.json.
conf="$crate/tauri.conf.json"
grep -q "\"identifier\": \"$bundle_id\"" "$conf" || die "$conf: identifier is not $bundle_id"
grep -q "\"mainBinaryName\": \"$exe_name\"" "$conf" || die "$conf: mainBinaryName is not $exe_name"
min_macos=$(sed -n 's/.*"minimumSystemVersion": *"\([^"]*\)".*/\1/p' "$conf")
[[ -z "$min_macos" || "$min_macos" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] \
    || die "$conf: bad minimumSystemVersion '$min_macos'"

# custom-protocol = a production Tauri build (what tauri-cli builds): no
# `cfg(dev)`, MACOSX_DEPLOYMENT_TARGET from minimumSystemVersion. The pages in
# ui/ are embedded either way (no devUrl).
if [[ -n "$target" ]]; then
    echo "==> cargo build --release -p nest-app --target $target"
    nice -n 10 cargo build --release --locked -p nest-app --features tauri/custom-protocol \
        --target "$target"
else
    echo "==> cargo build --release -p nest-app"
    nice -n 10 cargo build --release --locked -p nest-app --features tauri/custom-protocol
fi

target_dir=$(cargo metadata --no-deps --format-version 1 --locked \
    | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')
[[ "$target_dir" == /* && -d "$target_dir" ]] || die "cannot find cargo's target directory"
bin="$target_dir/${target:+$target/}release/nestwork-app"
[[ -f "$bin" && -x "$bin" ]] || die "missing build output $bin"
if [[ -n "$lipo_arch" ]]; then
    archs=$(lipo -archs "$bin")
    [[ "$archs" == "$lipo_arch" ]] || die "$bin is built for '$archs', not $lipo_arch"
fi

bundle_dir="${out:-$target_dir/bundle}"
app="$bundle_dir/Nestwork.app"
mkdir -p "$bundle_dir"
# Assemble next to the result, then swap it in: a failed run leaves the old
# bundle as it was.
stage=$(mktemp -d "$bundle_dir/.Nestwork.app.XXXXXX")
trap 'rm -rf -- "$stage"' EXIT
contents="$stage/Nestwork.app/Contents"
mkdir -p "$contents/MacOS" "$contents/Resources"
cp "$bin" "$contents/MacOS/$exe_name"
chmod 0755 "$contents/MacOS/$exe_name"

# Info.plist: crates/nest-app/Info.plist (LSUIElement: starts menu bar only; the
# app shows a Dock icon while a window is open, M-R3; the file tauri-build merges) plus the bundle keys. plutil writes the values, so
# nothing is spliced into XML by hand.
plist="$contents/Info.plist"
cp "$crate/Info.plist" "$plist"
set_key() { plutil -replace "$1" "-$2" "$3" "$plist"; }
set_key CFBundleDevelopmentRegion string en
set_key CFBundleIdentifier string "$bundle_id"
set_key CFBundleName string Nestwork
set_key CFBundleDisplayName string Nestwork
set_key CFBundleExecutable string "$exe_name"
set_key CFBundlePackageType string APPL
set_key CFBundleInfoDictionaryVersion string 6.0
set_key CFBundleShortVersionString string "$version"
set_key CFBundleVersion string "$version"
set_key LSApplicationCategoryType string public.app-category.utilities
set_key LSUIElement bool YES
set_key NSHighResolutionCapable bool YES
if [[ -n "$min_macos" ]]; then
    set_key LSMinimumSystemVersion string "$min_macos"
fi
if [[ -f "$crate/icons/icon.icns" ]]; then
    cp "$crate/icons/icon.icns" "$contents/Resources/icon.icns"
    set_key CFBundleIconFile string icon
fi
plutil -lint -s "$plist" || die "Info.plist does not lint"
printf 'APPL????' > "$contents/PkgInfo"

# Ad-hoc signature: no Developer ID, no notarization (local builds, plan §10).
# Extended attributes would make codesign refuse the bundle.
xattr -cr "$stage/Nestwork.app"
codesign --force --sign - --timestamp=none "$stage/Nestwork.app"
codesign --verify --deep --strict "$stage/Nestwork.app"

rm -rf -- "$app"
mv "$stage/Nestwork.app" "$app"

echo "==> built $app (Nestwork $version, ad-hoc signed)"
echo "Install: see docs/app-install.md. Do not run it from here: the LaunchAgents would point into the build directory."
