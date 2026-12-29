#!/usr/bin/env python3
"""Static FFI wiring & audit regression check for android/ + crates/mv-android/.

Checks:
  1. Every `core.<method>(` call in app-mediavault and app-streambridge exists
     on MvAndroidCore / SbAndroidCore in android/shared/.../Ffi.kt (prevents B-1).
  2. Every `external fun native*` in Ffi.kt has a matching #[no_mangle] JNI
     export in crates/mv-android/src/jni.rs (and no orphan exports).
  3. jni.rs looks up org/mediavault/shared/MvException (prevents B-4).
  4. crates/mv-android/Cargo.toml declares crate-type cdylib (prevents B-3).
  5. No hardcoded "mediavault-local" passphrase fallback in android/ (B-9).
  6. QrScanActivity and CAMERA permission declared in app-streambridge manifest (B-10).
  7. StreamBridge user-facing strings contain no channel-join / invite-link copy (R1/R2).
"""

from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent.parent
FFI_KT = ROOT / "android/shared/src/main/kotlin/org/mediavault/shared/Ffi.kt"
JNI_RS = ROOT / "crates/mv-android/src/jni.rs"
CARGO_TOML = ROOT / "crates/mv-android/Cargo.toml"
MV_SRC = ROOT / "android/app-mediavault/src/main/kotlin"
SB_SRC = ROOT / "android/app-streambridge/src/main/kotlin"
SB_STRINGS = ROOT / "android/app-streambridge/src/main/res/values/strings.xml"
SB_MANIFEST = ROOT / "android/app-streambridge/src/main/AndroidManifest.xml"


def parse_class_block(text: str, class_name: str) -> str:
    m = re.search(rf"class\s+{class_name}\s*\(", text)
    if not m:
        raise SystemExit(f"FAIL: class {class_name} not found in {FFI_KT}")
    start = text.index("{", m.end())
    depth = 0
    for i in range(start, len(text)):
        if text[i] == "{":
            depth += 1
        elif text[i] == "}":
            depth -= 1
            if depth == 0:
                return text[start : i + 1]
    raise SystemExit(f"FAIL: unbalanced braces for class {class_name}")


def declared_methods(block: str):
    externals = set(re.findall(r"\bexternal\s+fun\s+(\w+)\s*\(", block))
    facades = set(re.findall(r"(?<!external )\bfun\s+(\w+)\s*\(", block))
    return externals, facades


def check_app_calls(src_dir: Path, allowed: set, label: str, errors: list):
    call_re = re.compile(r"\bcore\.(\w+)\s*\(")
    checked = 0
    for path in sorted(src_dir.rglob("*.kt")):
        text = path.read_text(encoding="utf-8")
        for m in call_re.finditer(text):
            name = m.group(1)
            checked += 1
            if name not in allowed:
                line = text.count("\n", 0, m.start()) + 1
                errors.append(f"[B-1] {label}: {path.relative_to(ROOT)}:{line} calls unknown core.{name}()")
    print(f"Checked {checked} core.<method>() call sites in {label}")


def check_jni_exports(mv_ext: set, sb_ext: set, jni_text: str, errors: list):
    export_re = re.compile(
        r"fn\s+Java_org_mediavault_core_(MvAndroidCore|SbAndroidCore)_(\w+)\s*(?:<[^>]+>)?\s*\("
    )
    found = {"MvAndroidCore": set(), "SbAndroidCore": set()}
    for cls, fn_name in export_re.findall(jni_text):
        found[cls].add(fn_name)

    for cls, expected in [("MvAndroidCore", mv_ext), ("SbAndroidCore", sb_ext)]:
        missing = sorted(expected - found[cls])
        extra = sorted(found[cls] - expected)
        for m in missing:
            errors.append(f"[JNI] Missing export in jni.rs for {cls}.{m}")
        for e in extra:
            errors.append(f"[JNI] Extra export in jni.rs not declared in Ffi.kt: {cls}.{e}")
        print(f"JNI parity {cls}: {len(expected)} Kotlin externals, {len(found[cls])} Rust exports")


def check_sb_copy(errors: list):
    forbidden_re = re.compile(r"\b(join(?:ing)?\s+(?:a\s+|the\s+)?channel|invite\s+link)\b", re.IGNORECASE)
    files = list(SB_SRC.rglob("*.kt"))
    if SB_STRINGS.exists():
        files.append(SB_STRINGS)
    for path in sorted(files):
        for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            stripped = line.strip()
            if stripped.startswith("//") or stripped.startswith("*") or stripped.startswith("/*"):
                continue
            if forbidden_re.search(line):
                errors.append(f"[R1/R2] Forbidden join/invite copy in {path.relative_to(ROOT)}:{lineno}: {stripped}")


def main() -> int:
    errors = []
    ffi_text = FFI_KT.read_text(encoding="utf-8")
    jni_text = JNI_RS.read_text(encoding="utf-8")

    mv_block = parse_class_block(ffi_text, "MvAndroidCore")
    sb_block = parse_class_block(ffi_text, "SbAndroidCore")
    mv_ext, mv_fac = declared_methods(mv_block)
    sb_ext, sb_fac = declared_methods(sb_block)

    check_app_calls(MV_SRC, mv_ext | mv_fac, "app-mediavault", errors)
    check_app_calls(SB_SRC, sb_ext | sb_fac, "app-streambridge", errors)
    check_jni_exports(mv_ext, sb_ext, jni_text, errors)

    if "org/mediavault/shared/MvException" not in jni_text:
        errors.append("[B-4] jni.rs does not reference org/mediavault/shared/MvException")
    if "org/mediavault/core/MvException" in jni_text:
        errors.append("[B-4] jni.rs still references wrong class org/mediavault/core/MvException")

    cargo_text = CARGO_TOML.read_text(encoding="utf-8")
    if not re.search(r'crate-type\s*=\s*\[.*"cdylib".*\]', cargo_text):
        errors.append("[B-3] crates/mv-android/Cargo.toml missing crate-type = [\"cdylib\", ...]")

    for kt in list(MV_SRC.rglob("*.kt")) + list(SB_SRC.rglob("*.kt")):
        for lineno, line in enumerate(kt.read_text(encoding="utf-8").splitlines(), 1):
            stripped = line.strip()
            if stripped.startswith("//") or stripped.startswith("*") or stripped.startswith("/*"):
                continue
            if "mediavault-local" in line:
                errors.append(f"[B-9] Hardcoded passphrase fallback found in {kt.relative_to(ROOT)}:{lineno}")

    manifest_text = SB_MANIFEST.read_text(encoding="utf-8")
    if "android.permission.CAMERA" not in manifest_text:
        errors.append("[B-10] app-streambridge AndroidManifest.xml missing CAMERA permission")
    if "QrScanActivity" not in manifest_text:
        errors.append("[B-10] app-streambridge AndroidManifest.xml missing QrScanActivity declaration")

    # Check duplicate read_byte_array in nativePublisherImport (B-22)
    pub_idx = jni_text.find("Java_org_mediavault_core_SbAndroidCore_nativePublisherImport")
    if pub_idx != -1:
        snippet = jni_text[pub_idx : pub_idx + 900]
        if snippet.count("read_byte_array(") > 1:
            errors.append("[B-22] nativePublisherImport calls read_byte_array more than once")

    # Validate all XML files in android/ (catches leading whitespace before <?xml ...?>)
    import xml.etree.ElementTree as ET
    xml_count = 0
    for xml_path in sorted((ROOT / "android").rglob("*.xml")):
        if any(part in (".gradle", "build") for part in xml_path.parts):
            continue
        xml_count += 1
        raw_xml = xml_path.read_text(encoding="utf-8")
        try:
            ET.fromstring(raw_xml)
        except ET.ParseError as exc:
            errors.append(f"[XML] Malformed XML in {xml_path.relative_to(ROOT)}: {exc}")
    print(f"Validated {xml_count} XML resource/manifest files")

    check_sb_copy(errors)

    # Check JNI ABI contract (jni 0.21.1): extern "system" fns must take JNIEnv by value
    if "fn JNI_OnLoad(" not in jni_text:
        errors.append("[JNI] Missing JNI_OnLoad in crates/mv-android/src/jni.rs")
    bad_env_re = re.compile(r"pub\s+extern\s+\"system\"\s+fn\s+(\w+)[^{]*\benv\s*:\s*&mut\s+JNIEnv")
    for fn_name in bad_env_re.findall(jni_text):
        errors.append(f"[JNI-ABI] {fn_name} takes env: &mut JNIEnv instead of mut env: JNIEnv<'local>")

    # Check Rust core shims have no panicking .lock().unwrap() calls
    for rs_name in ("mvcore.rs", "sbcore.rs"):
        rs_path = ROOT / "crates/mv-android/src" / rs_name
        rs_text = rs_path.read_text(encoding="utf-8")
        for lineno, line in enumerate(rs_text.splitlines(), 1):
            if ".lock().unwrap()" in line:
                errors.append(f"[RUST] Panicking .lock().unwrap() in {rs_name}:{lineno}")

    # Check Ffi.kt declares nullable external fun return types (except nativeDrop(): Unit)
    for cls_name, block in [("MvAndroidCore", mv_block), ("SbAndroidCore", sb_block)]:
        for m in re.finditer(r"\bexternal\s+fun\s+(\w+)\s*\([^)]*\)\s*:\s*([^\s{=]+)", block):
            fn_name, ret_type = m.group(1), m.group(2)
            if not ret_type.endswith("?"):
                errors.append(f"[FFI-NULL] {cls_name}.{fn_name} returns non-null {ret_type}; expected nullable {ret_type}?")
        if "nativePtr == 0L" not in block:
            errors.append(f"[FFI-INIT] {cls_name} does not verify nativePtr != 0L after nativeInit")

    # Check Application classes capture initError instead of crashing in onCreate()
    for app_rel in (
        "android/app-mediavault/src/main/kotlin/org/mediavault/publisher/MvApp.kt",
        "android/app-streambridge/src/main/kotlin/org/mediavault/consumer/SbApp.kt",
    ):
        app_text = (ROOT / app_rel).read_text(encoding="utf-8")
        if "initError" not in app_text or "catch" not in app_text:
            errors.append(f"[STARTUP] {app_rel} must catch core init failures into initError")

    # Check MediaVault & StreamBridge never write invalid provenance "user" or unbounded readBytes()
    bad_prov_re = re.compile(r'provenance["\']?\s*[:,]\s*["\']user["\']')
    mv_theme_src = (ROOT / "android/shared/src/main/kotlin/org/mediavault/shared/MvTheme.kt").read_text(encoding="utf-8")
    theme_tabular_funs = set(re.findall(r"fun\s+(tabular\w+)\s*\(", mv_theme_src))
    for kt in list(MV_SRC.rglob("*.kt")) + list(SB_SRC.rglob("*.kt")):
        rel = kt.relative_to(ROOT)
        txt = kt.read_text(encoding="utf-8")
        for lineno, line in enumerate(txt.splitlines(), 1):
            stripped = line.strip()
            if stripped.startswith("//") or stripped.startswith("*") or stripped.startswith("/*"):
                continue
            if bad_prov_re.search(line):
                errors.append(f"[META] Invalid provenance 'user' (expected publisher_confirmed) in {rel}:{lineno}")
            if ".readBytes()" in line:
                errors.append(f"[MEM] Unbounded .readBytes() in {rel}:{lineno}; use readBoundedBytes()")
            for m in re.finditer(r"\b(tabular\w+)\b", line):
                if m.group(1) not in theme_tabular_funs:
                    errors.append(f"[THEME] Unresolved {m.group(1)}() in {rel}:{lineno}")
        # Verify MvException / ChecklistStep are imported when referenced
        imports = set(re.findall(r"^\s*import\s+([A-Za-z0-9_.*]+)", txt, re.M))
        if "org.mediavault.shared.*" not in imports:
            body = "\n".join(
                l for l in txt.splitlines()
                if not l.strip().startswith(("import ", "package ", "//", "*"))
            )
            for sym in ("MvException", "ChecklistStep", "ConfigSecretCodec", "DoctorClassifier", "CheckSeverity"):
                if re.search(rf"\b{sym}\b", body) and f"org.mediavault.shared.{sym}" not in imports:
                    errors.append(f"[IMPORT] Missing import org.mediavault.shared.{sym} in {rel}")

    if errors:
        print("\nSTATIC CHECK FAILED:")
        for e in errors:
            print(f"  - {e}")
        return 1

    print("\nALL STATIC FFI WIRING & REGRESSION CHECKS PASSED.")
    return 0


if __name__ == "__main__":
    sys.exit(main())

