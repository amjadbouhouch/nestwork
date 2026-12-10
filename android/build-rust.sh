#!/usr/bin/env bash
# Build libnest_mobile.so for Android and generate its Kotlin bindings.
#   NEST_ANDROID_ABIS   space-separated ABIs (default: arm64-v8a; add x86_64 for an emulator)
#   NEST_ANDROID_PROFILE cargo profile (default: android-dev; release for shipped APKs)
#   ANDROID_NDK_HOME    NDK 27 (default: newest 27.* under $ANDROID_HOME/ndk)
# Output: app/src/main/jniLibs/<abi>/libnest_mobile.so,
#         app/build/generated/uniffi/uniffi/ray_mobile/ray_mobile.kt
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$here/rust"

abis="${NEST_ANDROID_ABIS:-arm64-v8a}"
profile="${NEST_ANDROID_PROFILE:-android-dev}"
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Library/Android/sdk}}"
if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  ndk="$(find "$sdk/ndk" -mindepth 1 -maxdepth 1 -name '27.*' 2>/dev/null | sort -V | tail -1 || true)"
  [[ -n "$ndk" ]] || { echo "build-rust.sh: no NDK 27 under $sdk/ndk; set ANDROID_NDK_HOME" >&2; exit 1; }
  export ANDROID_NDK_HOME="$ndk"
fi
command -v cargo-ndk >/dev/null || { echo "build-rust.sh: cargo-ndk missing: cargo install cargo-ndk --locked" >&2; exit 1; }

targets=()
for abi in $abis; do targets+=(-t "$abi"); done

# cargo-ndk's own `-o` would also copy every other cdylib it built (ray-mobile is
# one too: a second 30 MB copy of the core), so copy only ours.
cargo ndk "${targets[@]}" --platform 26 build --locked -p nest-mobile --profile "$profile"
target_dir="$(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
for abi in $abis; do
  case "$abi" in
    arm64-v8a) triple=aarch64-linux-android ;;
    x86_64) triple=x86_64-linux-android ;;
    *) echo "build-rust.sh: unsupported ABI $abi" >&2; exit 1 ;;
  esac
  rm -rf "$here/app/src/main/jniLibs/$abi"
  mkdir -p "$here/app/src/main/jniLibs/$abi"
  cp "$target_dir/$triple/$profile/libnest_mobile.so" "$here/app/src/main/jniLibs/$abi/"
done

# Bindings from the built .so (library mode reads the ELF's UniFFI metadata),
# so the host never compiles the Rayfish core a second time.
first_abi="${abis%% *}"
out="$here/app/build/generated/uniffi"
rm -rf "$out"
cargo run --locked -q -p uniffi-bindgen -- generate \
  --library "$here/app/src/main/jniLibs/$first_abi/libnest_mobile.so" \
  --language kotlin --no-format --out-dir "$out"
[[ -f "$out/uniffi/ray_mobile/ray_mobile.kt" ]] || { echo "build-rust.sh: bindgen wrote no ray_mobile.kt" >&2; exit 1; }
echo "build-rust.sh: ok ($abis, $profile)"
