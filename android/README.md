# Android UX Layer — MediaVault (Publisher) + StreamBridge (Consumer)

Implementation of `ANDROID_UI_REQUIREMENTS.md` v1.0 on top of the m114 v3.8
Rust cores (SRD v3.8), updated to resolve the defects identified in `audit.md`
without altering core Rust application logic.

```
crates/mv-android/        Rust FFI core (A1–A26) + JNI cdylib exports
android/
├── shared/               Kotlin: typed FFI facade, MvException, MvTheme, Components
├── app-mediavault/       Publisher app — MV-S1…S13
├── app-streambridge/     Consumer app — SB-S1…S11, Media3 player, QR import
└── check_ffi_wiring.py   Static verifier (call sites, JNI parity, R1/R2, B-3/4/9/10/22)
```

## Architecture & Audit Fixes Applied

- **Core Rust logic untouched:** Only `crates/mv-android/` and `android/` are
  modified here; zero engine/crypto/protocol/store crates were altered.
- **Typed Kotlin FFI facade (`B-1`):** `MvAndroidCore` and `SbAndroidCore` in
  `android/shared/.../Ffi.kt` expose typed Kotlin methods over every `native*`
  external (`ParcelFileDescriptor.detachFd()` for `safCopy`, nullable `byId`/
  `label` defaults for `channelAdd`, JSON string decoding).
- **Packaging (`B-3`):** `crates/mv-android/Cargo.toml` declares
  `crate-type = ["cdylib", "rlib"]`. `crates/mv-android/build-rust-android.sh`
  runs `cargo ndk` with `-Wl,--allow-multiple-definition` and copies
  `libmv_android.so` to both apps' `src/main/jniLibs/<abi>/`.
- **Error contract (`B-4`, `B-5`, `B-28`):** `jni.rs` throws
  `org/mediavault/shared/MvException`, `nativeIdentityBackup` throws instead of
  returning null, and `error.rs` uses typed downcasts instead of substring
  heuristics.
- **Concurrency (`B-6`):** `jni.rs` stores `Option<Arc<...>>` and drops the
  JNI `MutexGuard` before running blocking core calls; `ServeService` fetches
  server status off the main thread.
- **SQLite init ordering (`B-7`):** `mvcore::init` and `sbcore::init` pre-init
  the libsql/live-telegram transport before the first rusqlite open when
  `live-telegram` is compiled and credentials exist, tracked via `AtomicBool`.
- **Consumer catalog & playback (`B-2`, `B-11`, `B-13`, `B-18`, `B-19`, `B-20`, `B-21`):**
  `title_detail` reads `catalog_entry` + `manifest_cache` JSON; `publisher_import`
  trims both ends and supports base64 (`mv_protocol::unb64`); `cache_clear`
  evicts active LRU engines/sessions and wipes `data_dir/cache`; `stream_url`
  uses the running server port; `TitleDetail`/`Player` auto-start the local
  server and mint one token per attempt; episodes are selectable; library search
  is debounced (300 ms) and paginated (`skip += 100`).
- **Publisher flows (`B-8`, `B-9`, `B-12`, `B-14`, `B-16`, `B-17`, `B-29`):**
  Login step 2 decodes the bare JSON string cleanly; identity backup requires
  a user-entered passphrase (no fallback constant); confirm-publish + auto-start,
  `ReleaseDetailScreen`, identity rotation, `job_show` stats/determinate bars,
  1.5 s live polling while running, and unique temp metadata files are wired.
- **Permissions, security & polish (`B-10`, `B-15`, `B-23`, `B-24`, `B-25`, `B-26`, `B-27`, `B-30`):**
  `CAMERA` and `QrScanActivity` are declared in StreamBridge; `FLAG_SECURE` is
  scoped to both Telegram sign-in screens, Identity, and LAN token editing;
  deep links (`mediavault://job`, `streambridge://title|import`) are handled;
  `POST_NOTIFICATIONS` is requested lazily on first publish/server start;
  ProGuard keep rules are configured; §R rule-3 `budgets` render in Diagnostics;
  `ErrorCard` copies technical details to the clipboard.

## Building

### 1. Rust core (`libmv_android.so`)

```bash
./crates/mv-android/build-rust-android.sh
```

Requires `rustup` Android targets (`aarch64-linux-android`,
`armv7-linux-androideabi`, `x86_64-linux-android`), `cargo-ndk`, and
`ANDROID_NDK_HOME`. `live-telegram` builds pass `-Wl,--allow-multiple-definition`
for the rusqlite/libsql symbol overlap.

### 2. Static FFI wiring check

```bash
python3 android/check_ffi_wiring.py
```

### 3. Android apps

Generate a matching Gradle wrapper (AGP 8.7.3 expects Gradle 8.9+), then build:

```bash
cd android
gradle wrapper --gradle-version 8.9
./gradlew :app-mediavault:assembleDebug :app-streambridge:assembleDebug
```

## Honest Verification Status

- **Verified statically in this environment:** `python3 android/check_ffi_wiring.py`
  confirms every Kotlin `core.<method>()` call matches `MvAndroidCore`/
  `SbAndroidCore`, every Kotlin `external fun native*` matches a `jni.rs` export,
  the `MvException` class path matches, `crate-type = ["cdylib"]` is declared,
  no hardcoded passphrase fallback remains, `QrScanActivity`/`CAMERA` are
  declared, and StreamBridge contains no channel-join/invite-link copy.
- **NOT executed in this container (toolchain absent):** `cargo test`,
  `cargo check --features "live-telegram,live-nostr,jni"`, `cargo ndk` `.so`
  builds, `android/` multi-app `gradlew assembleDebug`, and on-device/emulator
  Section M acceptance tests could not be run here because `cargo`, `rustc`,
  `cargo-ndk`, and an Android emulator are not installed.
- **Still pending / noted deviations:**
  - `android/gradlew` and `android/gradle/wrapper/*` are not checked in here;
    generate with `gradle wrapper --gradle-version 8.9` (do not copy the AI
    Studio template's Gradle 9.3.1 wrapper, which mismatches AGP 8.7.3).
  - Live progress uses **1.5 s polling** while jobs run rather than K.5 push
    callbacks; `discover_now` remains a blocking call returning a `SyncReport`.
  - Folder-tree SAF ingest (multi-file enumeration) and in-app publisher QR
    code generation remain follow-up work.
  - Full-workspace Rust test counts from earlier docs (e.g., "150 green") are
    **not** claimed here until re-run in a Rust-enabled environment.
