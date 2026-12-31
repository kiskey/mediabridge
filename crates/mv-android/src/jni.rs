//! JNI bindings (feature "jni") for the Android Gradle/NDK build.
//!
//! The Kotlin side declares `external fun` mirrors of these exports on
//! `org.mediavault.core.MvAndroidCore` / `org.mediavault.core.SbAndroidCore`.
//! Cores are stored behind `Arc` in `nativePtr`; every shim clones the `Arc`
//! and drops the JNI field guard BEFORE executing the core method so long
//! blocking operations never block `job_cancel`, `job_list`, `job_show`,
//! `serve_status`, or `telemetry` (B-6).
//!
//! ABI contract (`jni` 0.21.1): every exported `extern "system"` function
//! takes `mut env: JNIEnv<'local>` BY VALUE (not `&mut JNIEnv`), matching the
//! JVM's `JNIEnv *` parameter.
//!
//! Errors cross as `{"domain":…, "code":…, "kind":…, "detail":…, "retriable":…}`
//! JSON in a thrown `org.mediavault.shared.MvException` (B-4 / K.7). A `GlobalRef`
//! to `MvException` is cached in `JNI_OnLoad` / `nativeInit` so exception
//! throwing remains reliable across threads and classloaders.

use crate::error::FfiError;
use crate::mvcore::MediaVaultCore;
use crate::sbcore::StreamBridgeCore;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jstring, JavaVM as SysJavaVM, JNI_VERSION_1_6};
use jni::{JNIEnv, JavaVM};
use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, OnceLock};

static MV_EXCEPTION_CLASS: OnceLock<GlobalRef> = OnceLock::new();

fn clear_pending_exception(env: &mut JNIEnv) {
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
}

fn cache_mv_exception(env: &mut JNIEnv) {
    if MV_EXCEPTION_CLASS.get().is_some() {
        return;
    }
    clear_pending_exception(env);
    match env.find_class("org/mediavault/shared/MvException") {
        Ok(cls) => {
            if let Ok(gref) = env.new_global_ref(cls) {
                let _ = MV_EXCEPTION_CLASS.set(gref);
            } else {
                clear_pending_exception(env);
            }
        }
        Err(_) => {
            clear_pending_exception(env);
        }
    }
}

#[no_mangle]
pub extern "system" fn JNI_OnLoad(vm: *mut SysJavaVM, _reserved: *mut std::ffi::c_void) -> jint {
    if !vm.is_null() {
        if let Ok(java_vm) = unsafe { JavaVM::from_raw(vm) } {
            if let Ok(mut env) = java_vm.get_env() {
                cache_mv_exception(&mut env);
            }
        }
    }
    JNI_VERSION_1_6
}

fn panic_to_error(payload: Box<dyn Any + Send>) -> FfiError {
    let msg = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "native core panicked".to_string()
    };
    FfiError::runtime("E_PANIC", msg)
}

fn to_rs(env: &mut JNIEnv, s: &JString) -> String {
    if s.is_null() {
        return String::new();
    }
    match env.get_string(s) {
        Ok(x) => x.to_string_lossy().into_owned(),
        Err(_) => {
            clear_pending_exception(env);
            String::new()
        }
    }
}

fn to_json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string())
}

fn err_json(e: &FfiError) -> String {
    serde_json::json!({
        "domain": e.domain,
        "code": e.code,
        "kind": e.kind,
        "detail": e.detail,
        "retriable": e.retriable,
    })
    .to_string()
}

/// Copy a Java byte[] into a Rust Vec (backup restore / envelope import).
fn read_byte_array(env: &mut JNIEnv, raw: jbyteArray) -> Result<Vec<u8>, FfiError> {
    if raw.is_null() {
        return Err(FfiError::usage("E_NULL", "byte array argument is null"));
    }
    unsafe {
        let arr = JByteArray::from_raw(raw);
        let len = env
            .get_array_length(&arr)
            .map_err(|e| {
                clear_pending_exception(env);
                FfiError::runtime("E_JNI", format!("get_array_length: {e}"))
            })? as usize;
        let mut buf = vec![0i8; len];
        if len > 0 {
            env.get_byte_array_region(&arr, 0, &mut buf).map_err(|e| {
                clear_pending_exception(env);
                FfiError::runtime("E_JNI", format!("get_byte_array_region: {e}"))
            })?;
        }
        Ok(buf.into_iter().map(|b| b as u8).collect())
    }
}

fn throw_null<T>(env: &mut JNIEnv, e: &FfiError) -> *mut T {
    let msg = err_json(e);
    clear_pending_exception(env);

    // Prefer cached GlobalRef so throwing works reliably across all threads.
    let threw_cached = if let Some(gref) = MV_EXCEPTION_CLASS.get() {
        match env.new_local_ref(gref.as_obj()) {
            Ok(local) => env.throw_new(JClass::from(local), &msg).is_ok(),
            Err(_) => {
                clear_pending_exception(env);
                false
            }
        }
    } else {
        false
    };

    if !threw_cached {
        clear_pending_exception(env);
        // B-4: match Kotlin package org.mediavault.shared.MvException
        let thrown_mv = match env.find_class("org/mediavault/shared/MvException") {
            Ok(c) => env.throw_new(c, &msg).is_ok(),
            Err(_) => false,
        };
        if !thrown_mv {
            clear_pending_exception(env);
            if let Ok(c) = env.find_class("java/lang/RuntimeException") {
                let _ = env.throw_new(c, &msg);
            }
        }
    }
    std::ptr::null_mut()
}

fn throw(env: &mut JNIEnv, e: &FfiError) -> jstring {
    throw_null(env, e)
}

fn ret(env: &mut JNIEnv, s: String) -> jstring {
    match env.new_string(&s) {
        Ok(j) => j.into_raw(),
        Err(e) => throw(env, &FfiError::runtime("E_JNI", format!("new_string: {e}"))),
    }
}

fn read_native_ptr(env: &mut JNIEnv, cls: &JObject) -> Result<jlong, FfiError> {
    env.get_field(cls, "nativePtr", "J")
        .and_then(|v| v.j())
        .map_err(|e| {
            clear_pending_exception(env);
            FfiError::runtime("E_JNI", format!("read nativePtr: {e}"))
        })
}

fn clone_mv(env: &mut JNIEnv, cls: &JObject) -> Result<Arc<MediaVaultCore>, FfiError> {
    if read_native_ptr(env, cls)? == 0 {
        return Err(FfiError::runtime("E_INIT", "core not initialized (nativePtr == 0)"));
    }
    let res: Result<Option<Arc<MediaVaultCore>>, String> = {
        let raw = unsafe { env.get_rust_field::<_, _, Option<Arc<MediaVaultCore>>>(cls, "nativePtr") };
        match raw {
            Ok(guard) => Ok(guard.as_ref().cloned()),
            Err(e) => Err(e.to_string()),
        }
    };
    match res {
        Ok(Some(core)) => Ok(core),
        Ok(None) => Err(FfiError::runtime("E_INIT", "core not initialized")),
        Err(msg) => {
            clear_pending_exception(env);
            Err(FfiError::runtime("E_JNI", format!("get_rust_field(mv): {msg}")))
        }
    }
}

fn clone_sb(env: &mut JNIEnv, cls: &JObject) -> Result<Arc<StreamBridgeCore>, FfiError> {
    if read_native_ptr(env, cls)? == 0 {
        return Err(FfiError::runtime("E_INIT", "core not initialized (nativePtr == 0)"));
    }
    let res: Result<Option<Arc<StreamBridgeCore>>, String> = {
        let raw = unsafe { env.get_rust_field::<_, _, Option<Arc<StreamBridgeCore>>>(cls, "nativePtr") };
        match raw {
            Ok(guard) => Ok(guard.as_ref().cloned()),
            Err(e) => Err(e.to_string()),
        }
    };
    match res {
        Ok(Some(core)) => Ok(core),
        Ok(None) => Err(FfiError::runtime("E_INIT", "core not initialized")),
        Err(msg) => {
            clear_pending_exception(env);
            Err(FfiError::runtime("E_JNI", format!("get_rust_field(sb): {msg}")))
        }
    }
}

macro_rules! mv_call {
    ($env:expr, $cls:expr, $body:expr) => {{
        // B-6: clone Arc and drop the rust_field MutexGuard BEFORE invoking $body.
        let outcome: Result<String, FfiError> = match clone_mv($env, &$cls) {
            Ok(core) => match catch_unwind(AssertUnwindSafe(|| ($body)(core.as_ref()))) {
                Ok(res) => res.map(|v| to_json(&v)),
                Err(p) => Err(panic_to_error(p)),
            },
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
        let outcome: Result<String, FfiError> = match clone_sb($env, &$cls) {
            Ok(core) => match catch_unwind(AssertUnwindSafe(|| ($body)(core.as_ref()))) {
                Ok(res) => res.map(|v| to_json(&v)),
                Err(p) => Err(panic_to_error(p)),
            },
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
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    data_dir: JString<'local>,
) -> jstring {
    cache_mv_exception(&mut env);
    let dir = to_rs(&mut env, &data_dir);
    if dir.trim().is_empty() {
        return throw(&mut env, &FfiError::usage("E_INIT", "data_dir is empty"));
    }
    if let Ok(existing) = read_native_ptr(&mut env, &cls) {
        if existing != 0 {
            return ret(&mut env, serde_json::json!({"data_dir": dir.replace('\\', "/"), "reused": true}).to_string());
        }
    }
    let init_res = catch_unwind(AssertUnwindSafe(|| MediaVaultCore::init(&dir)))
        .unwrap_or_else(|p| Err(panic_to_error(p)));
    match init_res {
        Ok(core) => {
            if let Err(e) = unsafe {
                env.set_rust_field::<_, _, Option<Arc<MediaVaultCore>>>(
                    &cls,
                    "nativePtr",
                    Some(Arc::new(core)),
                )
            } {
                clear_pending_exception(&mut env);
                return throw(&mut env, &FfiError::runtime("E_JNI", format!("set_rust_field(mv): {e}")));
            }
            ret(&mut env, serde_json::json!({"data_dir": dir.replace('\\', "/")}).to_string())
        }
        Err(e) => throw(&mut env, &e),
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeDrop<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) {
    if read_native_ptr(&mut env, &cls).unwrap_or(0) != 0 {
        let _ = unsafe { env.take_rust_field::<_, _, Option<Arc<MediaVaultCore>>>(&cls, "nativePtr") };
        clear_pending_exception(&mut env);
    }
}

// ---- MediaVault (org.mediavault.core.MvAndroidCore) ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeConfigGet<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.config_get())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeConfigValidate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    toml: JString<'local>,
) -> jstring {
    let t = to_rs(&mut env, &toml);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.config_validate(&t).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeConfigSave<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    toml: JString<'local>,
) -> jstring {
    let t = to_rs(&mut env, &toml);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.config_save(&t).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityExists<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| Ok::<_, FfiError>(core.identity_exists()))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityCreate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.identity_create())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityShow<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.identity_show())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityRotate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.identity_rotate()
            .map(|(info, stmt)| serde_json::json!({"identity": info, "statement_b64": stmt}))
    })
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityRotationStatement<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    index: jlong,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        if index < 0 {
            return Err(FfiError::usage("E_INDEX", "rotation statement index must be non-negative"));
        }
        core.identity_rotation_statement(index as usize)
    })
}

/// B-5: throws MvException on failure instead of returning null.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityBackup<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    passphrase: JString<'local>,
) -> jbyteArray {
    let pw = to_rs(&mut env, &passphrase);
    let outcome = clone_mv(&mut env, &cls).and_then(|core| {
        catch_unwind(AssertUnwindSafe(|| core.identity_backup(&pw)))
            .unwrap_or_else(|p| Err(panic_to_error(p)))
    });
    match outcome {
        Ok(b) => match env.byte_array_from_slice(&b) {
            Ok(a) => a.into_raw(),
            Err(e) => throw_null(&mut env, &FfiError::runtime("E_JNI", format!("byte_array_from_slice: {e}"))),
        },
        Err(e) => throw_null(&mut env, &e),
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeIdentityRestore<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    bytes: jbyteArray,
    passphrase: JString<'local>,
    confirm_overwrite: jboolean,
) -> jstring {
    let pw = to_rs(&mut env, &passphrase);
    let data = match read_byte_array(&mut env, bytes) {
        Ok(v) => v,
        Err(e) => return throw(&mut env, &e),
    };
    let overwrite = confirm_overwrite != 0;
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.identity_restore(&data, &pw, overwrite))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgSetup<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    api_id: jlong,
    api_hash: JString<'local>,
) -> jstring {
    let h = to_rs(&mut env, &api_hash);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_setup(api_id, &h).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgRequestCode<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    phone: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &phone);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_request_code(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgSignIn<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    code: JString<'local>,
) -> jstring {
    let c = to_rs(&mut env, &code);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_sign_in(&c))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgCheckPassword<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    password: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &password);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_check_password(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgLogout<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_logout().map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgFetchLimits<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_fetch_limits())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelAdd<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    kind: JString<'local>,
    reference: JString<'local>,
    by_id: jlong,
    label: JString<'local>,
) -> jstring {
    let k = to_rs(&mut env, &kind);
    let r = to_rs(&mut env, &reference);
    let l = to_rs(&mut env, &label);
    let label_opt = if l.is_empty() { None } else { Some(l.as_str()) };
    let id_opt = if by_id == 0 { None } else { Some(by_id) };
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.channel_add(&k, &r, id_opt, label_opt))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelList<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.channel_list())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelVerify<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    label: JString<'local>,
) -> jstring {
    let l = to_rs(&mut env, &label);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.channel_verify(&l).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelRemove<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    label: JString<'local>,
) -> jstring {
    let l = to_rs(&mut env, &label);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.channel_remove(&l).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeRegistryUpdate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.registry_update())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelSetPolicy<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    policy: JString<'local>,
    replicas: jlong,
) -> jstring {
    let p = to_rs(&mut env, &policy);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.channel_set_policy(&p, replicas.max(1) as usize).map(|_| true)
    })
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeMetaParse<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    filename: JString<'local>,
) -> jstring {
    let f = to_rs(&mut env, &filename);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.meta_parse(&f))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeAiExtract<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    filename: JString<'local>,
    folder: JString<'local>,
    hints: JString<'local>,
) -> jstring {
    let f = to_rs(&mut env, &filename);
    let dir = to_rs(&mut env, &folder);
    let h = to_rs(&mut env, &hints);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.ai_extract(&f, &dir, &h))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeSafCopy<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    name: JString<'local>,
    read_fd: jint,
) -> jstring {
    if read_fd < 0 {
        return throw(&mut env, &FfiError::usage("E_IO", format!("invalid file descriptor: {read_fd}")));
    }
    let n = to_rs(&mut env, &name);
    // SAF-provided detached file descriptor: Rust takes ownership and closes it.
    use std::os::fd::FromRawFd;
    let file = unsafe { std::fs::File::from_raw_fd(read_fd) };
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.saf_copy(&n, file, None)
            .map(|(path, size, hash)| serde_json::json!({"path": path, "size": size, "sha256": hash}))
    })
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeStageAdd<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    path: JString<'local>,
    metadata_json: JString<'local>,
    reviewed_ai_json: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &path);
    let m = to_rs(&mut env, &metadata_json);
    let a = to_rs(&mut env, &reviewed_ai_json);
    let m_opt = if m.is_empty() { None } else { Some(m.as_str()) };
    let a_opt = if a.is_empty() { None } else { Some(a.as_str()) };
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.stage_add(&p, m_opt, a_opt))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobGroupsSummary<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.job_groups_summary())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativePublishStart<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    release_id: JString<'local>,
) -> jstring {
    let r = to_rs(&mut env, &release_id);
    let r_opt = if r.is_empty() { None } else { Some(r.as_str()) };
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.publish_start(r_opt))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobCancel<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    release_id: JString<'local>,
) -> jstring {
    let r = to_rs(&mut env, &release_id);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.job_cancel(&r).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobRetry<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    release_id: JString<'local>,
) -> jstring {
    let r = to_rs(&mut env, &release_id);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.job_retry(&r).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobList<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.job_list())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobShow<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    release_id: JString<'local>,
) -> jstring {
    let r = to_rs(&mut env, &release_id);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.job_show(&r))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeJobClean<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.job_clean())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeStagingClean<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    days: jlong,
    dry_run: jboolean,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.staging_clean(days.max(0) as u64, dry_run != 0)
    })
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeLibraryList<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.library_list())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeReleaseShow<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    release_id: JString<'local>,
) -> jstring {
    let r = to_rs(&mut env, &release_id);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.release_show(&r))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeCatalogStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.catalog_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeCatalogSnapshot<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.catalog_snapshot())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeWithdraw<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    release_id: JString<'local>,
) -> jstring {
    let r = to_rs(&mut env, &release_id);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.withdraw(&r).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeNostrPublish<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.nostr_publish())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeNostrStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.nostr_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeNostrStatusDetail<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.nostr_status_detail())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeDirectoryPublish<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.directory_publish())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeDirectoryStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.directory_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeGovernorDiagnostics<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.governor_diagnostics())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeDoctor<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.doctor())
}

// ---- StreamBridge (org.mediavault.core.SbAndroidCore) ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeInit<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    data_dir: JString<'local>,
) -> jstring {
    cache_mv_exception(&mut env);
    let dir = to_rs(&mut env, &data_dir);
    if dir.trim().is_empty() {
        return throw(&mut env, &FfiError::usage("E_INIT", "data_dir is empty"));
    }
    if let Ok(existing) = read_native_ptr(&mut env, &cls) {
        if existing != 0 {
            return ret(&mut env, serde_json::json!({"data_dir": dir.replace('\\', "/"), "reused": true}).to_string());
        }
    }
    let init_res = catch_unwind(AssertUnwindSafe(|| StreamBridgeCore::init(&dir)))
        .unwrap_or_else(|p| Err(panic_to_error(p)));
    match init_res {
        Ok(core) => {
            if let Err(e) = unsafe {
                env.set_rust_field::<_, _, Option<Arc<StreamBridgeCore>>>(
                    &cls,
                    "nativePtr",
                    Some(Arc::new(core)),
                )
            } {
                clear_pending_exception(&mut env);
                return throw(&mut env, &FfiError::runtime("E_JNI", format!("set_rust_field(sb): {e}")));
            }
            ret(&mut env, serde_json::json!({"data_dir": dir.replace('\\', "/")}).to_string())
        }
        Err(e) => throw(&mut env, &e),
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDrop<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) {
    if read_native_ptr(&mut env, &cls).unwrap_or(0) != 0 {
        let _ = unsafe { env.take_rust_field::<_, _, Option<Arc<StreamBridgeCore>>>(&cls, "nativePtr") };
        clear_pending_exception(&mut env);
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeConfigGet<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.config_get())
}

/// 30.8 audit §10.2 (patch 5.5): effective playback config for Media3 wiring.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePlaybackConfig<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.playback_config())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeConfigValidate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    toml: JString<'local>,
) -> jstring {
    let t = to_rs(&mut env, &toml);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.config_validate(&t).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeConfigSave<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    toml: JString<'local>,
) -> jstring {
    let t = to_rs(&mut env, &toml);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.config_save(&t).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.tg_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgSetup<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    api_id: jlong,
    api_hash: JString<'local>,
) -> jstring {
    let h = to_rs(&mut env, &api_hash);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.tg_setup(api_id, &h).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgRequestCode<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    phone: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &phone);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.tg_request_code(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgSignIn<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    code: JString<'local>,
) -> jstring {
    let c = to_rs(&mut env, &code);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.tg_sign_in(&c))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgCheckPassword<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    password: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &password);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.tg_check_password(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgLogout<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.tg_logout().map(|_| true))
}

/// B-22: single read_byte_array call (removed duplicate local-ref wrapper).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherImport<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    bytes: jbyteArray,
) -> jstring {
    let data = match read_byte_array(&mut env, bytes) {
        Ok(v) => v,
        Err(e) => return throw(&mut env, &e),
    };
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.publisher_import(&data))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherList<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.publisher_list())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherVerify<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    publisher_id: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &publisher_id);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.publisher_verify(&p))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherRemove<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    publisher_id: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &publisher_id);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.publisher_remove(&p).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDiscoverNow<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.discover_now())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeServeStart<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    port: jlong,
) -> jstring {
    let port = if port == 0 { None } else { Some(port as u16) };
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.serve_start(port))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeServeStop<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.serve_stop().map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeServeStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| Ok::<_, FfiError>(core.serve_status()))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeStremioTest<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.stremio_test())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCatalogList<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    kind: JString<'local>,
    skip: jlong,
) -> jstring {
    let k = to_rs(&mut env, &kind);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.catalog_list(&k, skip.max(0) as usize))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCatalogSearch<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    q: JString<'local>,
) -> jstring {
    let q = to_rs(&mut env, &q);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.catalog_search(&q))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTitleDetail<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    title_id: JString<'local>,
) -> jstring {
    let t = to_rs(&mut env, &title_id);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.title_detail(&t))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeStreamUrl<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    kind: JString<'local>,
    id: JString<'local>,
) -> jstring {
    let k = to_rs(&mut env, &kind);
    let i = to_rs(&mut env, &id);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.stream_url(&k, &i))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeStreamUrlForRelease<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    release_id: JString<'local>,
    loopback_only: jboolean,
) -> jstring {
    let r = to_rs(&mut env, &release_id);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| {
        core.stream_url_for_release(&r, loopback_only != 0)
    })
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeVerifyRelease<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    release_id: JString<'local>,
) -> jstring {
    let r = to_rs(&mut env, &release_id);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.verify_release(&r))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCacheStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.cache_status())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCacheClear<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.cache_clear().map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCacheReindex<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.cache_reindex().map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTelemetry<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.telemetry())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDoctor<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.doctor())
}

// ---- Review 3.0 additions: MediaVault (org.mediavault.core.MvAndroidCore) ----

/// §5.4: safe Telegram credential/session snapshot (no transport, no secrets).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTelegramSettingsSnapshot<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.telegram_settings_snapshot())
}

/// §5.4: replace credentials. An empty `api_hash` string preserves the stored secret.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgUpdateCredentials<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    api_id: jlong,
    api_hash: JString<'local>,
) -> jstring {
    let h = to_rs(&mut env, &api_hash);
    let hash: Option<&str> = if h.trim().is_empty() { None } else { Some(&h) };
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.tg_update_credentials(api_id as i64, hash).map(|_| true)
    })
}

/// §5.4: explicit credential removal (distinct from sign-out).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgClearCredentials<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_clear_credentials().map(|_| true))
}

/// §6.3: enumerate the account's Telegram channels (destination discovery).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeTgListChannels<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.tg_list_channels())
}

/// §6.3: add a discovered channel by internal Telegram id (no invite link).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelAddDiscovered<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    kind: JString<'local>,
    tg_channel_id: jlong,
    title: JString<'local>,
    label: JString<'local>,
) -> jstring {
    let k = to_rs(&mut env, &kind);
    let t = to_rs(&mut env, &title);
    let l = to_rs(&mut env, &label);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.channel_add_discovered(
            &k,
            tg_channel_id as i64,
            if t.is_empty() { None } else { Some(&t) },
            if l.is_empty() { None } else { Some(&l) },
        )
    })
}

/// §6.4: REAL server-side write-permission check for a destination.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeChannelCheckAccess<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    label: JString<'local>,
) -> jstring {
    let l = to_rs(&mut env, &label);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.channel_check_access(&l))
}

/// §7.3: AI provider connection test (`Ai ConfigTest` parity).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeAiConfigTest<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.ai_config_test())
}

// ---- Review 3.0 additions: StreamBridge (org.mediavault.core.SbAndroidCore) ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTelegramSettingsSnapshot<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.telegram_settings_snapshot())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgUpdateCredentials<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    api_id: jlong,
    api_hash: JString<'local>,
) -> jstring {
    let h = to_rs(&mut env, &api_hash);
    let hash: Option<&str> = if h.trim().is_empty() { None } else { Some(&h) };
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| {
        core.tg_update_credentials(api_id as i64, hash).map(|_| true)
    })
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeTgClearCredentials<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.tg_clear_credentials().map(|_| true))
}

/// §7.2: Publisher Details (`Publisher Show` parity).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativePublisherShow<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    publisher_id: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &publisher_id);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.publisher_show(&p))
}

/// §7.2: sync one publisher (`sync --publisher` parity).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeSyncPublisher<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    publisher_id: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &publisher_id);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.sync_publisher(&p))
}

/// §7.2: Nostr discovery status (relay pool / trusted operator).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeNostrStatusDetail<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.nostr_status_detail())
}

/// §7.2: directory status for StreamBridge.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDirectoryStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.directory_status())
}

/// §10.4: aggregate home/settings snapshot (one FFI round-trip).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeHomeSnapshot<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.home_snapshot())
}

// ---- Follow-up audit §2: incremental discovery operation (StreamBridge) ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDiscoverStart<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.discover_start())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDiscoverStatus<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    operation_id: jlong,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.discover_status(operation_id.max(0) as u64))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeDiscoverCancel<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    operation_id: jlong,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| {
        core.discover_cancel(operation_id.max(0) as u64).map(|_| true)
    })
}

// ---- Follow-up audit §6.1: typed settings snapshot/patch contract ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeSettingsSnapshot<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.settings_snapshot())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeSettingsUpdate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    patch_json: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &patch_json);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.settings_update(&p))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeSettingsSnapshot<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.settings_snapshot())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeSettingsUpdate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    patch_json: JString<'local>,
) -> jstring {
    let p = to_rs(&mut env, &patch_json);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.settings_update(&p))
}

// ---- Follow-up audit §6.1: explicit secret actions (never in patches) ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeAiSetKey<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    key: JString<'local>,
) -> jstring {
    let k = to_rs(&mut env, &key);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.ai_set_key(&k).map(|_| true))
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeLanSetToken<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    token: JString<'local>,
) -> jstring {
    let t = to_rs(&mut env, &token);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.lan_set_token(&t).map(|_| true))
}

/// Follow-up2 audit §5 P1.1: title-centric Library page (one row per title).
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCatalogTitles<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    kind: JString<'local>,
    skip: jlong,
    sort: JString<'local>,
) -> jstring {
    let k = to_rs(&mut env, &kind);
    let so = to_rs(&mut env, &sort);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| {
        core.catalog_titles_page(&k, skip.max(0) as usize, "", &so).map(|p| p.rows)
    })
}


/// 30.4 audit: paged, kind-aware title catalog query with search + total_matching.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeCatalogTitlesPage<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    kind: JString<'local>,
    skip: jlong,
    query: JString<'local>,
    sort: JString<'local>,
) -> jstring {
    let k = to_rs(&mut env, &kind);
    let q = to_rs(&mut env, &query);
    let so = to_rs(&mut env, &sort);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| {
        core.catalog_titles_page(&k, skip.max(0) as usize, &q, &so)
    })
}

/// Follow-up2 audit §6 P1.1: paged/filtered MediaVault Library query.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeLibraryListPage<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    query: JString<'local>,
    status_filter: JString<'local>,
    skip: jlong,
    limit: jlong,
) -> jstring {
    let q = to_rs(&mut env, &query);
    let f = to_rs(&mut env, &status_filter);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.library_list_page(&q, &f, skip.max(0) as usize, limit.max(1) as usize)
    })
}

/// 30.8 audit: title-group paginated MediaVault Library query.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeLibraryTitleGroupsPage<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    query: JString<'local>,
    status_filter: JString<'local>,
    skip: jlong,
    limit: jlong,
) -> jstring {
    let q = to_rs(&mut env, &query);
    let f = to_rs(&mut env, &status_filter);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.library_title_groups_page(&q, &f, skip.max(0) as usize, limit.max(1) as usize)
    })
}

/// 30.8 audit: lazy-loaded editions for one MediaVault title group.
#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeLibraryTitleEditions<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    title_id: JString<'local>,
    status_filter: JString<'local>,
    skip: jlong,
    limit: jlong,
) -> jstring {
    let tid = to_rs(&mut env, &title_id);
    let f = to_rs(&mut env, &status_filter);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        core.library_title_editions(&tid, &f, skip.max(0) as usize, limit.max(1) as usize)
    })
}

// ---- Follow-up2 30.3: Nostr relay topology options (both apps) ----

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeNostrRelayOptions<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    mv_call!(&mut env, cls, |core: &MediaVaultCore| core.nostr_relay_options())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_MvAndroidCore_nativeNostrRelayUpdate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    mode: JString<'local>,
    enabled: jboolean,
    root_relays: JString<'local>,
    relay_pool: JString<'local>,
    replace_pool: jboolean,
) -> jstring {
    let m = to_rs(&mut env, &mode);
    let roots = to_rs(&mut env, &root_relays);
    let pool = to_rs(&mut env, &relay_pool);
    mv_call!(&mut env, cls, |core: &MediaVaultCore| {
        let root_list: Vec<String> = serde_json::from_str(&roots)
            .map_err(|e| FfiError::usage("E_JSON", format!("invalid root_relays JSON array: {e}")))?;
        let pool_list: Vec<String> = serde_json::from_str(&pool)
            .map_err(|e| FfiError::usage("E_JSON", format!("invalid relay_pool JSON array: {e}")))?;
        core.nostr_relay_update(&m, enabled != 0, &root_list, &pool_list, replace_pool != 0)
    })
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeNostrRelayOptions<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
) -> jstring {
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| core.nostr_relay_options())
}

#[no_mangle]
pub extern "system" fn Java_org_mediavault_core_SbAndroidCore_nativeNostrRelayUpdate<'local>(
    mut env: JNIEnv<'local>,
    cls: JObject<'local>,
    mode: JString<'local>,
    enabled: jboolean,
    root_relays: JString<'local>,
    relay_pool: JString<'local>,
    replace_pool: jboolean,
) -> jstring {
    let m = to_rs(&mut env, &mode);
    let roots = to_rs(&mut env, &root_relays);
    let pool = to_rs(&mut env, &relay_pool);
    sb_call!(&mut env, cls, |core: &StreamBridgeCore| {
        let root_list: Vec<String> = serde_json::from_str(&roots)
            .map_err(|e| FfiError::usage("E_JSON", format!("invalid root_relays JSON array: {e}")))?;
        let pool_list: Vec<String> = serde_json::from_str(&pool)
            .map_err(|e| FfiError::usage("E_JSON", format!("invalid relay_pool JSON array: {e}")))?;
        core.nostr_relay_update(&m, enabled != 0, &root_list, &pool_list, replace_pool != 0)
    })
}
