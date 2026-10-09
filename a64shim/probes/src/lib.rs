//! 产品执行路径的独立设备探针。业务引擎不包含 JNI 探针入口。
pub mod production;
mod reference;

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_github_rosetta_dbtprobe_DbtProbeService_prepareSignals(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) -> jni::sys::jboolean {
    u8::from(a64shim::runtime::signal::install().is_ok())
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_github_rosetta_dbtprobe_DbtProbeService_startGo(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) -> jni::sys::jboolean {
    u8::from(a64shim::runtime::sys::probe_start_go().is_ok())
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_github_rosetta_dbtprobe_DbtProbeService_stopGo(
    _env: jni::JNIEnv,
    _class: jni::objects::JClass,
) -> jni::sys::jboolean {
    u8::from(a64shim::runtime::sys::probe_stop_go().is_ok())
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_github_rosetta_dbtprobe_DbtProbeService_runNative(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    directory: jni::objects::JString,
    remote: jni::objects::JObject,
    execution_filter: jni::sys::jboolean,
) -> jni::sys::jstring {
    a64shim::runtime::sys::ExecutionFilter::probe_set_enabled(execution_filter != 0);
    let directory: String = match env.get_string(&directory) {
        Ok(value) => value.into(),
        Err(_) => return core::ptr::null_mut(),
    };
    let mut writer = |file: &std::fs::File, offset: u64, bytes: &[u8]| -> Result<(), String> {
        use jni::objects::{JObject, JValue};
        use std::os::fd::AsRawFd;
        let bytes = env
            .byte_array_from_slice(bytes)
            .map_err(|e| e.to_string())?;
        let bytes = JObject::from(bytes);
        let called = env
            .call_static_method(
                "com/github/rosetta/dbtprobe/DbtProbeService",
                "writeRemote",
                "(Lcom/github/rosetta/dbtprobe/IProbeWriter;IJ[B)I",
                &[
                    JValue::Object(&remote),
                    JValue::Int(file.as_raw_fd()),
                    JValue::Long(offset as i64),
                    JValue::Object(&bytes),
                ],
            )
            .and_then(|value| value.i());
        let pid = match called {
            Ok(pid) => pid,
            Err(error) => {
                if env.exception_check().unwrap_or(false) {
                    let _ = env.exception_describe();
                    let _ = env.exception_clear();
                }
                return Err(format!("Binder 写入调用失败: {error}"));
            }
        };
        if pid <= 0 || pid == a64shim::runtime::sys::pid() {
            return Err(format!("FD 写入没有发生在另一个进程: pid={pid}"));
        }
        Ok(())
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if remote.is_null() {
            production::run(&directory)
        } else {
            production::run_with_writer(&directory, Some(&mut writer))
        }
    }));
    let text = match result {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => format!("FAIL: {error}"),
        Err(_) => "FAIL: 探针发生 panic".into(),
    };
    env.new_string(text)
        .map_or(core::ptr::null_mut(), |text| text.into_raw())
}
