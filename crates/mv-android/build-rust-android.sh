
#!/usr/bin/env bash
set -euo pipefail

# Build the mv_android Rust cdylib for Android ABIs and copy libmv_android.so
# into BOTH apps' src/main/jniLibs/<abi>/ directories (fixes B-3).
#
# Prerequisites:
#   rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
#   cargo install cargo-ndk
#   ANDROID_NDK_HOME set to your NDK r26+ path

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MANIFEST="${REPO_ROOT}/crates/mv-android/Cargo.toml"
OUT_MV="${REPO_ROOT}/android/app-mediavault/src/main/jniLibs"
OUT_SB="${REPO_ROOT}/android/app-streambridge/src/main/jniLibs"
FEATURES="${MV_ANDROID_FEATURES:-live-telegram,live-nostr,jni}"
PLATFORM="${MV_ANDROID_PLATFORM:-26}"

# Needed for rusqlite + libsql symbol overlap when live-telegram is enabled.
export RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,--allow-multiple-definition"

if ! command -v cargo-ndk >/dev/null 2>&1; then
    echo "error: cargo-ndk not found. Install with: cargo install cargo-ndk" >&2
    exit 1
fi

mkdir -p "${OUT_MV}" "${OUT_SB}"

cargo ndk \
    -o "${OUT_MV}" \
    --manifest-path "${MANIFEST}" \
    --platform "${PLATFORM}" \
    -t arm64-v8a \
    -t armeabi-v7a \
    -t x86_64 \
    build --profile android-release --features "${FEATURES}"

for abi in arm64-v8a armeabi-v7a x86_64; do
    src="${OUT_MV}/${abi}/libmv_android.so"
    if [[ ! -f "${src}" ]]; then
        echo "error: expected ${src} was not produced (check crate-type=cdylib)" >&2
        exit 1
    fi
    mkdir -p "${OUT_SB}/${abi}"
    cp -f "${src}" "${OUT_SB}/${abi}/libmv_android.so"
done

echo "Done: libmv_android.so copied to both app-mediavault and app-streambridge jniLibs."
