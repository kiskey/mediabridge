//! JNI bindings (feature "jni") for the Android Gradle/NDK build.
//!
//! The Kotlin side declares `external fun` mirrors of these exports on
//! `org.mediavault.core.MvAndroidCore` / `org.mediavault.core.SbAndroidCore`.
//! Cores are stored behind `Arc` in `nativePtr`; every shim clones the `Arc`
//! and drops the JNI field guard BEFORE executing the core method so long
//! blocking operations never block `job_cancel`, `job_list`, `job_show`,
//! `serve_status`, or `telemetry` (B-6).
//!
//! Errors cross as `{"domain":…, "code":…, "kind":…, "detail":…, "retriable":…}`
//! JSON in a thrown `org.mediavault.shared.MvException` (B-4 / K.7).

use crate::mvcore::MediaVaultCore;
use crate::sbcore::StreamBridgeCore;
use jni::objects::{JByteArray, JObject, JString};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jstring};
use jni::JNIEnv;
use std::sync::Arc;

fn to_rs(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(|x| x.to_string_lossy().into_owned()).unwrap_or_default()
}

fn to_json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string())
}

fn err_json(e: &crate::error::FfiError) -> String {
    serde_json::json!({
        "domain": e.domain, "code": e.code, "kind": e.kind,
        "detail": e.detail, "retriable": e.retriable
    })
    .to_string()
}

/// Copy a Java byte[] into a Rust Vec (backup restore / envelope import).
fn read_byte_array(env: &mut JNIEnv, raw: jbyteArray) -> Result<Vec<u8>, crate::error::FfiError> {
    if raw.is_null() {
        return Err(crate::error::FfiError::usage("E_NULL", "byte array argument is null"));
    }
    unsafe {
        let arr = JByteArray::from_raw(raw);
        let len = env
            .get_array_length(&arr)
            .map_err(|e| crate::error::FfiError::runtime("E_JNI", format!("{e}")))? as usize;
        let mut buf = vec![0i8; len];
        env.get_byte_array_region(&arr, 0, &mut buf)
            .map_err(|e| crate::error::FfiError::runtime("E_JNI", format!("{e}")))?;
        Ok(buf.into_iter().map(|b| b as u8).collect())
    }
}

fn throw_null<T>(env: &mut JNIEnv, e: &crate::error::FfiError) -> *mut T {
    let msg = err_json(e);
    // B-4: match Kotlin package org.mediavault.shared.MvException
    let cls = env.find_class("org/mediavault/shared/MvException").ok();
    if let Some(c) = cls {
        let _ = env.throw_new(c, &msg);
    } else if let Ok(c) = env.find_class("java/lang/RuntimeException") {
        let _ = env.throw_new(c, &msg);
    }
    std::ptr::null_mut()
}

fn throw(env: &mut JNIEnv, e: &crate::error::FfiError) -> jstring {
    throw_null(env, e)
}

fn ret(env: &mut JNIEnv, s: String) -> jstring {
    match env.new_string(s) {
        Ok(j) => j.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

fn clone_mv(env: &mut JNIEnv, cls: &JObject) -> Result<Arc<MediaVaultCore>, crate::error::FfiError> {
    let guard = unsafe { env.get_rust_field::<_, _, Option<Arc<MediaVaultCore>>>(cls, "nativePtr") }
        .map_err(|e| crate::error::FfiError::runtime("E_JNI", format!("{e}")))?;
    guard
        .as_ref()
        .cloned()
        .ok_or_else(|| crate::error::FfiError::runtime("E_INIT", "core not initialized"))
}

fn clone_sb(env: &mut JNIEnv, cls: &JObject) -> Result<Arc<StreamBridgeCore>, crate::error::FfiError> {
    let guard = unsafe { env.get_rust_field::<_, _, Option<Arc<StreamBridgeCore>>>(cls, "nativePtr") }
        .map_err(|e| crate::error::FfiError::runtime("E_JNI", format!("{e}")))?;
    guard
        .as_ref()
        .cloned()
        .ok_or_else(|| crate::error::FfiError::runtime("E_INIT", "core not initialized"))
}

macro_rules! mv_call {
    ($env:expr, $cls:expr, $body:expr) => {{
        // B-6: clone Arc and drop the rust_field MutexGuard BEFORE invoking $body.
        let outcome: Result<String, crate::error::FfiError> = match clone_mv($env, &$cls) {
            Ok(core) => ($body)(core.as_ref()).map(|v| to_json(&v)),
            Err(e) => Err(e),
        };
        match outcome {
            Ok(s) => ret($env, s),
            Err(e) => throw($env, &e),
        }
    }};
}

macro_rules! sb_call {
    ($env:expr, $cls:expr, $body:expr) => {{
        // B-6: clone Arc and drop the rust_field MutexGuard BEFORE invoking $body.
        let outcome: Result<String, crate::error::FfiError> = match clone_sb($env, &$cls) {
            Ok(core) => ($body)(core.as_ref()).map(|v| to_json(&v)),
            Err(e) => Err(e),
        };
        match outcome {
            Ok(s) => ret($env, s),
            Err(e) => throw($env, &e),
        }
    }};
}

// ================= lifecycle =================

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeInit(
    env: &mut JNIEnv,
    cls: JObject,
    data_dir: JString,
) -> jstring {
    let dir = to_rs(env, &data_dir);
    match MediaVaultCore::init(&dir) {
        Ok(core) => {
            if let Err(e) = unsafe {
                env.set_rust_field::<_, _, Option<Arc<MediaVaultCore>>>(
                    &cls,
                    "nativePtr",
                    Some(Arc::new(core)),
                )
            } {
                return throw(env, &crate::error::FfiError::runtime("E_JNI", format!("{e}")));
            }
            ret(env, serde_json::json!({"data_dir": dir.replace('\\', "/")}).to_string())
        }
        Err(e) => throw(env, &e),
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeDrop(
    env: &mut JNIEnv,
    cls: JObject,
) {
    let _ = unsafe { env.take_rust_field::<_, _, Option<Arc<MediaVaultCore>>>(&cls, "nativePtr") };
}

// ---- MediaVault (org.mediavault.core.MvAndroidCore) ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeConfigGet(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.config_get())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeConfigValidate(
    env: &mut JNIEnv, cls: JObject, toml: JString,
) -> jstring {
    let t = to_rs(env, &toml);
    mv_call!(env, cls, |core: &MediaVaultCore| core.config_validate(&t).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeConfigSave(
    env: &mut JNIEnv, cls: JObject, toml: JString,
) -> jstring {
    let t = to_rs(env, &toml);
    mv_call!(env, cls, |core: &MediaVaultCore| core.config_save(&t).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityExists(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| Ok::<_, crate::error::FfiError>(core.identity_exists()))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityCreate(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.identity_create())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityShow(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.identity_show())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityRotate(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| {
        core.identity_rotate()
            .map(|(info, stmt)| serde_json::json!({"identity": info, "statement_b64": stmt}))
    })
}

/// B-5: throws MvException on failure instead of returning null.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityBackup(
    env: &mut JNIEnv, cls: JObject, passphrase: JString,
) -> jbyteArray {
    let pw = to_rs(env, &passphrase);
    let outcome = clone_mv(env, &cls).and_then(|core| core.identity_backup(&pw));
    match outcome {
        Ok(b) => match env.byte_array_from_slice(&b) {
            Ok(a) => a.into_raw(),
            Err(e) => throw_null(env, &crate::error::FfiError::runtime("E_JNI", format!("{e}"))),
        },
        Err(e) => throw_null(env, &e),
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityRestore(
    env: &mut JNIEnv, cls: JObject, bytes: jbyteArray, passphrase: JString,
) -> jstring {
    let pw = to_rs(env, &passphrase);
    let data = match read_byte_array(env, bytes) {
        Ok(v) => v,
        Err(e) => return throw(env, &e),
    };
    mv_call!(env, cls, |core: &MediaVaultCore| core.identity_restore(&data, &pw))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgStatus(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.tg_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgSetup(
    env: &mut JNIEnv, cls: JObject, api_id: jlong, api_hash: JString,
) -> jstring {
    let h = to_rs(env, &api_hash);
    mv_call!(env, cls, |core: &MediaVaultCore| core.tg_setup(api_id, &h).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgRequestCode(
    env: &mut JNIEnv, cls: JObject, phone: JString,
) -> jstring {
    let p = to_rs(env, &phone);
    mv_call!(env, cls, |core: &MediaVaultCore| core.tg_request_code(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgSignIn(
    env: &mut JNIEnv, cls: JObject, code: JString,
) -> jstring {
    let c = to_rs(env, &code);
    mv_call!(env, cls, |core: &MediaVaultCore| core.tg_sign_in(&c))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgCheckPassword(
    env: &mut JNIEnv, cls: JObject, password: JString,
) -> jstring {
    let p = to_rs(env, &password);
    mv_call!(env, cls, |core: &MediaVaultCore| core.tg_check_password(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgLogout(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.tg_logout().map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgFetchLimits(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.tg_fetch_limits())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelAdd(
    env: &mut JNIEnv, cls: JObject, kind: JString, reference: JString, by_id: jlong, label: JString,
) -> jstring {
    let k = to_rs(env, &kind);
    let r = to_rs(env, &reference);
    let l = to_rs(env, &label);
    let label_opt = if l.is_empty() { None } else { Some(l.as_str()) };
    let id_opt = if by_id == 0 { None } else { Some(by_id) };
    mv_call!(env, cls, |core: &MediaVaultCore| core.channel_add(&k, &r, id_opt, label_opt))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelList(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.channel_list())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelVerify(
    env: &mut JNIEnv, cls: JObject, label: JString,
) -> jstring {
    let l = to_rs(env, &label);
    mv_call!(env, cls, |core: &MediaVaultCore| core.channel_verify(&l).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelRemove(
    env: &mut JNIEnv, cls: JObject, label: JString,
) -> jstring {
    let l = to_rs(env, &label);
    mv_call!(env, cls, |core: &MediaVaultCore| core.channel_remove(&l).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeRegistryUpdate(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.registry_update())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelSetPolicy(
    env: &mut JNIEnv, cls: JObject, policy: JString, replicas: jlong,
) -> jstring {
    let p = to_rs(env, &policy);
    mv_call!(env, cls, |core: &MediaVaultCore| core.channel_set_policy(&p, replicas.max(1) as usize).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeMetaParse(
    env: &mut JNIEnv, cls: JObject, filename: JString,
) -> jstring {
    let f = to_rs(env, &filename);
    mv_call!(env, cls, |core: &MediaVaultCore| core.meta_parse(&f))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeAiExtract(
    env: &mut JNIEnv, cls: JObject, filename: JString, folder: JString, hints: JString,
) -> jstring {
    let f = to_rs(env, &filename);
    let dir = to_rs(env, &folder);
    let h = to_rs(env, &hints);
    mv_call!(env, cls, |core: &MediaVaultCore| core.ai_extract(&f, &dir, &h))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeSafCopy(
    env: &mut JNIEnv, cls: JObject, name: JString, read_fd: jint,
) -> jstring {
    let n = to_rs(env, &name);
    // SAF-provided detached file descriptor: Rust takes ownership and closes it.
    use std::os::fd::FromRawFd;
    let file = unsafe { std::fs::File::from_raw_fd(read_fd) };
    mv_call!(env, cls, |core: &MediaVaultCore| {
        core.saf_copy(&n, file, None)
            .map(|(path, size, hash)| serde_json::json!({"path": path, "size": size, "sha256": hash}))
    })
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeStageAdd(
    env: &mut JNIEnv, cls: JObject, path: JString, metadata_json: JString,
) -> jstring {
    let p = to_rs(env, &path);
    let m = to_rs(env, &metadata_json);
    let m_opt = if m.is_empty() { None } else { Some(m.as_str()) };
    mv_call!(env, cls, |core: &MediaVaultCore| core.stage_add(&p, m_opt))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativePublishStart(
    env: &mut JNIEnv, cls: JObject, release_id: JString,
) -> jstring {
    let r = to_rs(env, &release_id);
    let r_opt = if r.is_empty() { None } else { Some(r.as_str()) };
    mv_call!(env, cls, |core: &MediaVaultCore| core.publish_start(r_opt))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobCancel(
    env: &mut JNIEnv, cls: JObject, release_id: JString,
) -> jstring {
    let r = to_rs(env, &release_id);
    mv_call!(env, cls, |core: &MediaVaultCore| core.job_cancel(&r).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobRetry(
    env: &mut JNIEnv, cls: JObject, release_id: JString,
) -> jstring {
    let r = to_rs(env, &release_id);
    mv_call!(env, cls, |core: &MediaVaultCore| core.job_retry(&r).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobList(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.job_list())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobShow(
    env: &mut JNIEnv, cls: JObject, release_id: JString,
) -> jstring {
    let r = to_rs(env, &release_id);
    mv_call!(env, cls, |core: &MediaVaultCore| core.job_show(&r))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobClean(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.job_clean())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeStagingClean(
    env: &mut JNIEnv, cls: JObject, days: jlong, dry_run: jboolean,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.staging_clean(days.max(0) as u64, dry_run != 0))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeLibraryList(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.library_list())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeReleaseShow(
    env: &mut JNIEnv, cls: JObject, release_id: JString,
) -> jstring {
    let r = to_rs(env, &release_id);
    mv_call!(env, cls, |core: &MediaVaultCore| core.release_show(&r))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeCatalogStatus(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.catalog_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeCatalogSnapshot(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.catalog_snapshot())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeWithdraw(
    env: &mut JNIEnv, cls: JObject, release_id: JString,
) -> jstring {
    let r = to_rs(env, &release_id);
    mv_call!(env, cls, |core: &MediaVaultCore| core.withdraw(&r).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeNostrPublish(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.nostr_publish())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeNostrStatus(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.nostr_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeNostrStatusDetail(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.nostr_status_detail())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeDirectoryPublish(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.directory_publish())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeDirectoryStatus(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.directory_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeGovernorDiagnostics(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.governor_diagnostics())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeDoctor(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    mv_call!(env, cls, |core: &MediaVaultCore| core.doctor())
}

// ---- StreamBridge (org.mediavault.core.SbAndroidCore) ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeInit(
    env: &mut JNIEnv, cls: JObject, data_dir: JString,
) -> jstring {
    let dir = to_rs(env, &data_dir);
    match StreamBridgeCore::init(&dir) {
        Ok(core) => {
            if let Err(e) = unsafe {
                env.set_rust_field::<_, _, Option<Arc<StreamBridgeCore>>>(
                    &cls,
                    "nativePtr",
                    Some(Arc::new(core)),
                )
            } {
                return throw(env, &crate::error::FfiError::runtime("E_JNI", format!("{e}")));
            }
            ret(env, serde_json::json!({"data_dir": dir.replace('\\', "/")}).to_string())
        }
        Err(e) => throw(env, &e),
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDrop(
    env: &mut JNIEnv, cls: JObject,
) {
    let _ = unsafe { env.take_rust_field::<_, _, Option<Arc<StreamBridgeCore>>>(&cls, "nativePtr") };
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeConfigGet(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.config_get())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeConfigValidate(
    env: &mut JNIEnv, cls: JObject, toml: JString,
) -> jstring {
    let t = to_rs(env, &toml);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.config_validate(&t).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeConfigSave(
    env: &mut JNIEnv, cls: JObject, toml: JString,
) -> jstring {
    let t = to_rs(env, &toml);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.config_save(&t).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgStatus(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.tg_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgSetup(
    env: &mut JNIEnv, cls: JObject, api_id: jlong, api_hash: JString,
) -> jstring {
    let h = to_rs(env, &api_hash);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.tg_setup(api_id, &h).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgRequestCode(
    env: &mut JNIEnv, cls: JObject, phone: JString,
) -> jstring {
    let p = to_rs(env, &phone);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.tg_request_code(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgSignIn(
    env: &mut JNIEnv, cls: JObject, code: JString,
) -> jstring {
    let c = to_rs(env, &code);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.tg_sign_in(&c))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgCheckPassword(
    env: &mut JNIEnv, cls: JObject, password: JString,
) -> jstring {
    let p = to_rs(env, &password);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.tg_check_password(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgLogout(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.tg_logout().map(|_| true))
}

/// B-22: single read_byte_array call (removed duplicate local-ref wrapper).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherImport(
    env: &mut JNIEnv, cls: JObject, bytes: jbyteArray,
) -> jstring {
    let data = match read_byte_array(env, bytes) {
        Ok(v) => v,
        Err(e) => return throw(env, &e),
    };
    sb_call!(env, cls, |core: &StreamBridgeCore| core.publisher_import(&data))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherList(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.publisher_list())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherVerify(
    env: &mut JNIEnv, cls: JObject, publisher_id: JString,
) -> jstring {
    let p = to_rs(env, &publisher_id);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.publisher_verify(&p))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherRemove(
    env: &mut JNIEnv, cls: JObject, publisher_id: JString,
) -> jstring {
    let p = to_rs(env, &publisher_id);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.publisher_remove(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDiscoverNow(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.discover_now())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeServeStart(
    env: &mut JNIEnv, cls: JObject, port: jlong,
) -> jstring {
    let port = if port == 0 { None } else { Some(port as u16) };
    sb_call!(env, cls, |core: &StreamBridgeCore| core.serve_start(port))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeServeStop(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.serve_stop().map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeServeStatus(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| Ok::<_, crate::error::FfiError>(core.serve_status()))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeStremioTest(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.stremio_test())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCatalogList(
    env: &mut JNIEnv, cls: JObject, kind: JString, skip: jlong,
) -> jstring {
    let k = to_rs(env, &kind);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.catalog_list(&k, skip.max(0) as usize))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCatalogSearch(
    env: &mut JNIEnv, cls: JObject, q: JString,
) -> jstring {
    let q = to_rs(env, &q);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.catalog_search(&q))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTitleDetail(
    env: &mut JNIEnv, cls: JObject, title_id: JString,
) -> jstring {
    let t = to_rs(env, &title_id);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.title_detail(&t))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeStreamUrl(
    env: &mut JNIEnv, cls: JObject, kind: JString, id: JString,
) -> jstring {
    let k = to_rs(env, &kind);
    let i = to_rs(env, &id);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.stream_url(&k, &i))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeVerifyRelease(
    env: &mut JNIEnv, cls: JObject, release_id: JString,
) -> jstring {
    let r = to_rs(env, &release_id);
    sb_call!(env, cls, |core: &StreamBridgeCore| core.verify_release(&r))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCacheStatus(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.cache_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCacheClear(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.cache_clear().map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCacheReindex(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.cache_reindex().map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTelemetry(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.telemetry())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDoctor(
    env: &mut JNIEnv, cls: JObject,
) -> jstring {
    sb_call!(env, cls, |core: &StreamBridgeCore| core.doctor())
}
