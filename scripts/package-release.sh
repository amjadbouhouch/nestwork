#!/usr/bin/env bash
# Pack one release archive (plan-xplat §2.1) and check its layout:
#
#   scripts/package-release.sh --platform <platform> --version X.Y.Z \
#       --cli <nestwork binary> [--app <Nestwork.app | nestwork-app.exe>] --notices <html> --out <dir>
#
# <platform>: macos-arm64, macos-x86_64 (need --app: the Nestwork.app bundle),
# linux-x86_64, linux-aarch64 (CLI only until the Linux app lands, X-L1),
# windows-x86_64 (needs --app: the tray app's nestwork-app.exe, X-WA1).
# Writes <dir>/nestwork-vX.Y.Z-<platform>.tar.gz holding, at the top level:
#   bin/nestwork, Nestwork.app/ (macOS), LICENSE-MIT, LICENSE-APACHE,
#   THIRD-PARTY-LICENSES.html (the --notices file);
# for Windows <dir>/nestwork-vX.Y.Z-windows-x86_64.zip holding nestwork.exe
# (the --cli file), nestwork-app.exe (the --app file) and the same three
# license files, written by bsdtar
# (Windows' own tar.exe, macOS tar, or `bsdtar` from libarchive-tools).
# The listing must equal expected_listing below, file for file: a new or
# missing file fails here (and in scripts/release-test.sh) until the list is
# changed on purpose. On failure no archive is left behind.
set -euo pipefail

die() {
    echo "package-release.sh: $*" >&2
    exit 1
}

usage() {
    echo "usage: scripts/package-release.sh --platform <platform> --version X.Y.Z --cli <file> [--app <Nestwork.app | nestwork-app.exe>] --notices <file> --out <dir>" >&2
    exit 2
}

# Sorted (LC_ALL=C) listing of a good archive for <platform>.
expected_listing() {
    {
        case "$1" in
            windows-*) printf '%s\n' LICENSE-APACHE LICENSE-MIT THIRD-PARTY-LICENSES.html nestwork.exe nestwork-app.exe ;;
            *) printf '%s\n' LICENSE-APACHE LICENSE-MIT THIRD-PARTY-LICENSES.html bin/ bin/nestwork ;;
        esac
        case "$1" in
            macos-*)
                printf '%s\n' \
                    Nestwork.app/ \
                    Nestwork.app/Contents/ \
                    Nestwork.app/Contents/Info.plist \
                    Nestwork.app/Contents/MacOS/ \
                    Nestwork.app/Contents/MacOS/Nestwork \
                    Nestwork.app/Contents/PkgInfo \
                    Nestwork.app/Contents/Resources/ \
                    Nestwork.app/Contents/Resources/icon.icns \
                    Nestwork.app/Contents/_CodeSignature/ \
                    Nestwork.app/Contents/_CodeSignature/CodeResources
                ;;
        esac
    } | LC_ALL=C sort
}

# A tar that writes zip files: bsdtar (libarchive).
bsdtar_path() {
    local t
    case "$(uname -s)" in
        MINGW* | MSYS* | CYGWIN*)
            t="${SYSTEMROOT:-C:\\Windows}\\System32\\tar.exe"
            if [[ -f "$t" ]]; then
                echo "$t"
                return 0
            fi
            ;;
    esac
    for t in bsdtar tar; do
        command -v "$t" >/dev/null 2>&1 || continue
        # Not grep -q: under pipefail an early exit could fail the pipe.
        if "$t" --version 2>/dev/null | grep bsdtar >/dev/null; then
            command -v "$t"
            return 0
        fi
    done
    return 1
}

platform="" version="" cli="" app="" notices="" out=""
while (($# > 0)); do
    (($# >= 2)) || usage
    case "$1" in
        --platform) platform=$2 ;;
        --version) version=$2 ;;
        --cli) cli=$2 ;;
        --app) app=$2 ;;
        --notices) notices=$2 ;;
        --out) out=$2 ;;
        *) usage ;;
    esac
    shift 2
done
[[ -n "$platform" && -n "$version" && -n "$cli" && -n "$notices" && -n "$out" ]] || usage
[[ "$version" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || die "bad version '$version'"
case "$platform" in
    macos-arm64 | macos-x86_64 | windows-x86_64) [[ -n "$app" ]] || die "$platform needs --app" ;;
    linux-x86_64 | linux-aarch64) [[ -z "$app" ]] || die "$platform archives hold no app yet" ;;
    *) die "unknown platform '$platform'" ;;
esac
[[ -f "$cli" ]] || die "no CLI binary at $cli"
[[ -f "$notices" ]] || die "no notices file at $notices"
case "$platform" in
    macos-*) [[ -d "$app" ]] || die "no app bundle at $app" ;;
    windows-*) [[ -f "$app" ]] || die "no app exe at $app" ;;
esac
mkdir -p "$out"
out=$(cd "$out" && pwd)

root=$(cd "$(dirname "$0")/.." && pwd)
stage=$(mktemp -d)
case "$platform" in
    windows-*) name="nestwork-v$version-$platform.zip" ;;
    *) name="nestwork-v$version-$platform.tar.gz" ;;
esac
archive="$out/$name"
packed=no
cleanup() {
    rm -rf -- "$stage"
    if [[ "$packed" != yes ]]; then rm -f -- "$archive"; fi
}
trap cleanup EXIT

cp "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$stage/"
cp "$notices" "$stage/THIRD-PARTY-LICENSES.html"
chmod 0644 "$stage/LICENSE-MIT" "$stage/LICENSE-APACHE" "$stage/THIRD-PARTY-LICENSES.html"
if [[ "$platform" == windows-* ]]; then
    cp "$cli" "$stage/nestwork.exe"
    cp "$app" "$stage/nestwork-app.exe"
    entries=(nestwork.exe nestwork-app.exe LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.html)
else
    mkdir "$stage/bin"
    cp "$cli" "$stage/bin/nestwork"
    chmod 0755 "$stage/bin/nestwork"
    entries=(bin LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.html)
fi
if [[ "$platform" == macos-* ]]; then
    # -R keeps the bundle as built (signature files included); the workflow
    # verifies the signature again after unpacking the archive.
    cp -R "$app" "$stage/Nestwork.app"
    entries+=(Nestwork.app)
fi

if [[ "$platform" == windows-* ]]; then
    bsdtar=$(bsdtar_path) || die "a zip needs bsdtar (Windows tar.exe, macOS tar, or libarchive-tools)"
    # Relative names from inside the stage: Windows' tar.exe does not read
    # Git Bash's /c/... paths.
    (cd "$stage" && "$bsdtar" --format zip -cf "$name" "${entries[@]}")
    mv -- "$stage/$name" "$archive"
    listing=$(cd "$out" && "$bsdtar" -tf "$name" | tr -d '\r' | LC_ALL=C sort)
else
    # COPYFILE_DISABLE: macOS tar would otherwise add ._* AppleDouble entries.
    COPYFILE_DISABLE=1 tar -czf "$archive" -C "$stage" "${entries[@]}"
    listing=$(tar -tzf "$archive" | LC_ALL=C sort)
fi

if [[ "$listing" != "$(expected_listing "$platform")" ]]; then
    echo "package-release.sh: $archive: unexpected layout (- expected, + got):" >&2
    diff <(expected_listing "$platform") <(printf '%s\n' "$listing") >&2 || true
    exit 1
fi
packed=yes
echo "$archive"
