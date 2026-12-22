//! The single JNI boundary for `net.taily.TailyHost`.
//!
//! All `extern "system"` functions and raw-buffer access live here; the rest
//! of the crate is plain Rust. Kotlin side:
//!
//! ```kotlin
//! object TailyHost {
//!     init { System.loadLibrary("taily_android") }
//!     external fun nativeStart(capsJson: String): Int
//!     external fun nativeStop()
//!     external fun nativePushFrame(buffer: ByteBuffer, width: Int, height: Int, stride: Int): Int
//!     external fun nativePushEncoded(nals: ByteArray, isKeyframe: Boolean): Int
//!     external fun nativeStatus(): String
//!     external fun nativeTakeKeyframeRequest(): Boolean
//!     @JvmStatic fun nativeOnInput(eventBytes: ByteArray) { ... }
//! }
//! ```
//!
//! Input events are delivered to Kotlin as the same binary wire bytes
//! (`taily_core::input::InputEvent::encode`), decoded by `InputEventCodec.kt`.

use std::sync::{Arc, Mutex, OnceLock};

use jni::objects::{GlobalRef, JByteArray, JByteBuffer, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jint, JNI_FALSE, JNI_TRUE};
use jni::{JNIEnv, JavaVM};

use taily_core::input::InputEvent;

use crate::config::{HostConfig, TAILY_VERSION};
use crate::engine::InputCallback;
use crate::runtime::HostRuntime;

static RUNTIME: OnceLock<Mutex<Option<HostRuntime>>> = OnceLock::new();

fn runtime_cell() -> &'static Mutex<Option<HostRuntime>> {
    RUNTIME.get_or_init(|| Mutex::new(None))
}

/// Delivers decoded input events to Kotlin `TailyHost.nativeOnInput(ByteArray)`.
///
/// Holds a global ref to `net/taily/TailyHost` captured from the Java thread in
/// `nativeStart`: `FindClass` on a native-attached thread uses the bootstrap
/// class loader and cannot see app classes.
struct JniInputCallback {
    vm: JavaVM,
    class: GlobalRef,
}

impl InputCallback for JniInputCallback {
    fn on_input(&self, event: &InputEvent) {
        let Ok(bytes) = event.encode() else {
            return;
        };
        let Ok(mut env) = self.vm.attach_current_thread() else {
            return;
        };
        let Ok(arr) = env.byte_array_from_slice(&bytes) else {
            return;
        };
        let obj = JObject::from(arr);
        let _ = env.call_static_method(
            &self.class,
            "nativeOnInput",
            "([B)V",
            &[JValue::Object(&obj)],
        );
        if env.exception_check().unwrap_or(false) {
            let _ = env.exception_clear();
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_net_taily_TailyHost_nativeStart(
    mut env: JNIEnv,
    _class: JClass,
    caps_json: JString,
) -> jint {
    let json: String = match env.get_string(&caps_json) {
        Ok(s) => s.into(),
        Err(_) => return -1,
    };
    let config = match HostConfig::from_json(&json) {
        Ok(c) => c,
        Err(_) => return -2,
    };
    let vm = match env.get_java_vm() {
        Ok(vm) => vm,
        Err(_) => return -3,
    };
    let class = match env.find_class("net/taily/TailyHost") {
        Ok(c) => c,
        Err(_) => return -5,
    };
    let class = match env.new_global_ref(class) {
        Ok(c) => c,
        Err(_) => return -5,
    };
    let sink: Arc<dyn InputCallback> = Arc::new(JniInputCallback { vm, class });

    let mut cell = runtime_cell().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut old) = cell.take() {
        old.stop();
    }
    match HostRuntime::start(config, sink) {
        Ok(rt) => {
            *cell = Some(rt);
            0
        }
        Err(_) => -4,
    }
}

#[no_mangle]
pub extern "system" fn Java_net_taily_TailyHost_nativeStop(_env: JNIEnv, _class: JClass) {
    let mut cell = runtime_cell().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut rt) = cell.take() {
        rt.stop();
    }
}

#[no_mangle]
pub extern "system" fn Java_net_taily_TailyHost_nativePushFrame(
    env: JNIEnv,
    _class: JClass,
    buffer: JByteBuffer,
    width: jint,
    height: jint,
    stride: jint,
) -> jint {
    if width <= 0 || height <= 0 || stride <= 0 {
        return -1;
    }
    let ptr = match env.get_direct_buffer_address(&buffer) {
        Ok(p) => p,
        Err(_) => return -2,
    };
    let cap = match env.get_direct_buffer_capacity(&buffer) {
        Ok(c) => c,
        Err(_) => return -3,
    };
    if ptr.is_null() || cap == 0 {
        return -2;
    }
    // SAFETY: JNI guarantees a direct buffer's address is valid for `cap`
    // bytes for the duration of this call; Kotlin holds the buffer.
    let slice = unsafe { std::slice::from_raw_parts(ptr, cap) };
    let cell = runtime_cell().lock().unwrap_or_else(|e| e.into_inner());
    let Some(rt) = cell.as_ref() else {
        return -4;
    };
    match rt.push_frame_bgra(slice, width as u32, height as u32, stride as u32) {
        Ok(_) => 0,
        Err(_) => -5,
    }
}

#[no_mangle]
pub extern "system" fn Java_net_taily_TailyHost_nativePushEncoded(
    env: JNIEnv,
    _class: JClass,
    nals: JByteArray,
    is_keyframe: jboolean,
) -> jint {
    let bytes: Vec<u8> = match env.convert_byte_array(&nals) {
        Ok(b) => b,
        Err(_) => return -1,
    };
    let cell = runtime_cell().lock().unwrap_or_else(|e| e.into_inner());
    let Some(rt) = cell.as_ref() else {
        return -2;
    };
    match rt.push_encoded(&bytes, is_keyframe != JNI_FALSE) {
        Ok(_) => 0,
        Err(_) => -3,
    }
}

#[no_mangle]
pub extern "system" fn Java_net_taily_TailyHost_nativeTakeKeyframeRequest(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    let cell = runtime_cell().lock().unwrap_or_else(|e| e.into_inner());
    match cell.as_ref() {
        Some(rt) if rt.take_keyframe_request() => JNI_TRUE,
        _ => JNI_FALSE,
    }
}

/// Incremented by Kotlin's AccessibilityService after handling an input event
/// (surfaced as `inputApplied` in `/api/status`).
#[no_mangle]
pub extern "system" fn Java_net_taily_TailyHost_nativeNoteInputApplied(
    _env: JNIEnv,
    _class: JClass,
) {
    crate::engine::note_input_applied();
}

#[no_mangle]
pub extern "system" fn Java_net_taily_TailyHost_nativeStatus<'a>(
    env: JNIEnv<'a>,
    _class: JClass<'a>,
) -> JString<'a> {
    let json = {
        let cell = runtime_cell().lock().unwrap_or_else(|e| e.into_inner());
        match cell.as_ref() {
            Some(rt) => rt.status_json(),
            None => serde_json::json!({
                "ok": false,
                "status": "stopped",
                "version": TAILY_VERSION
            })
            .to_string(),
        }
    };
    match env.new_string(json) {
        Ok(s) => s,
        Err(_) => JString::default(),
    }
}
