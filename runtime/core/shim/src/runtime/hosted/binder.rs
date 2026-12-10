//! NDK Binder (`libbinder_ndk.so`, API 29) 服务端与 JNI 构造入口。
//!
//! 仅承载 `com.github.rosetta.sys.core.IExecutor` 契约：Sentry（Go）经 NDK Binder
//! 直接与本进程内的 Rust 执行端通信，不经过 Java Binder Stub 或 UniFFI/JNA 桥接。

use super::Executor;
use crate::bootstrap::Bootstrap;
use prost::Message;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    io,
    os::fd::{FromRawFd, OwnedFd},
    path::PathBuf,
    ptr,
    sync::{Arc, Mutex, OnceLock},
};

const INTERFACE_DESCRIPTOR: &CStr = c"com.github.rosetta.sys.core.IExecutor";
const TX_ATTACH: u32 = ndk_binder::FIRST_CALL_TRANSACTION;
const TX_CREATE_THREAD: u32 = ndk_binder::FIRST_CALL_TRANSACTION + 1;
const TX_START_THREAD: u32 = ndk_binder::FIRST_CALL_TRANSACTION + 2;

mod jni {
    use core::ffi::{c_char, c_void};

    /// `JNIEnv` 在 C ABI 中指向 `struct JNINativeInterface` 函数指针表。
    pub type JniEnv = *const *const c_void;
    pub type JClass = *mut c_void;
    pub type JObject = *mut c_void;
    pub type JString = *mut c_void;
    pub type JInt = i32;
    pub type JBoolean = u8;

    /// JNI 1.1 规范冻结的 `JNINativeInterface` 槽位索引（已与 NDK `jni.h` 核对）。
    pub const GET_STRING_UTF_CHARS_SLOT: usize = 169;
    pub const RELEASE_STRING_UTF_CHARS_SLOT: usize = 170;

    pub type GetStringUtfCharsFn = unsafe extern "C" fn(
        env: *mut JniEnv,
        string: JString,
        is_copy: *mut JBoolean,
    ) -> *const c_char;
    pub type ReleaseStringUtfCharsFn =
        unsafe extern "C" fn(env: *mut JniEnv, string: JString, utf: *const c_char);
}

#[allow(non_camel_case_types)]
mod ndk_binder {
    use super::jni;
    use std::ffi::{c_char, c_int, c_void};

    pub const FIRST_CALL_TRANSACTION: u32 = 1;

    pub const STATUS_OK: i32 = 0;
    pub const STATUS_BAD_VALUE: i32 = -libc::EINVAL;
    pub const STATUS_UNKNOWN_TRANSACTION: i32 = -libc::EBADMSG;
    pub const STATUS_FAILED_TRANSACTION: i32 = i32::MIN + 2;

    pub const EX_SECURITY: i32 = -1;
    pub const EX_ILLEGAL_ARGUMENT: i32 = -3;
    pub const EX_ILLEGAL_STATE: i32 = -5;

    #[repr(C)]
    pub struct AIBinder {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct AIBinder_Class {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct AParcel {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct AStatus {
        _private: [u8; 0],
    }

    pub type OnCreate = unsafe extern "C" fn(args: *mut c_void) -> *mut c_void;
    pub type OnDestroy = unsafe extern "C" fn(user_data: *mut c_void);
    pub type OnTransact = unsafe extern "C" fn(
        binder: *mut AIBinder,
        code: u32,
        input: *const AParcel,
        output: *mut AParcel,
    ) -> i32;
    pub type ByteArrayAllocator = unsafe extern "C" fn(
        array_data: *mut c_void,
        length: i32,
        out_buffer: *mut *mut i8,
    ) -> bool;

    #[link(name = "binder_ndk")]
    unsafe extern "C" {
        pub fn AIBinder_Class_define(
            interface_descriptor: *const c_char,
            on_create: OnCreate,
            on_destroy: OnDestroy,
            on_transact: OnTransact,
        ) -> *mut AIBinder_Class;
        pub fn AIBinder_new(clazz: *const AIBinder_Class, args: *mut c_void) -> *mut AIBinder;
        pub fn AIBinder_getUserData(binder: *mut AIBinder) -> *mut c_void;
        pub fn AIBinder_getCallingUid() -> libc::uid_t;
        pub fn AIBinder_decStrong(binder: *mut AIBinder);
        pub fn AIBinder_toJavaBinder(env: *mut jni::JniEnv, binder: *mut AIBinder) -> jni::JObject;

        pub fn AParcel_readByteArray(
            parcel: *const AParcel,
            array_data: *mut c_void,
            allocator: ByteArrayAllocator,
        ) -> i32;
        pub fn AParcel_writeByteArray(
            parcel: *mut AParcel,
            array_data: *const i8,
            length: i32,
        ) -> i32;
        pub fn AParcel_readUint32(parcel: *const AParcel, value: *mut u32) -> i32;
        pub fn AParcel_writeInt32(parcel: *mut AParcel, value: i32) -> i32;
        pub fn AParcel_readParcelFileDescriptor(parcel: *const AParcel, fd: *mut c_int) -> i32;
        pub fn AParcel_writeStatusHeader(parcel: *mut AParcel, status: *const AStatus) -> i32;

        pub fn AStatus_newOk() -> *mut AStatus;
        pub fn AStatus_fromExceptionCodeWithMessage(
            exception: i32,
            message: *const c_char,
        ) -> *mut AStatus;
        pub fn AStatus_delete(status: *mut AStatus);
    }
}

enum EndpointPhase {
    Idle,
    Attaching,
    Attached(Arc<Executor>),
    Failed,
}

struct EndpointState {
    max_threads: u32,
    trusted_uid: u32,
    cache_directory: PathBuf,
    phase: Mutex<EndpointPhase>,
}

impl EndpointState {
    fn new(max_threads: u32, trusted_uid: u32, cache_directory: PathBuf) -> Self {
        Self {
            max_threads,
            trusted_uid,
            cache_directory,
            phase: Mutex::new(EndpointPhase::Idle),
        }
    }

    fn executor(&self) -> Result<Arc<Executor>, (i32, &'static str)> {
        let phase = self.phase.lock().expect("executor endpoint state poisoned");
        match &*phase {
            EndpointPhase::Attached(executor) => Ok(Arc::clone(executor)),
            EndpointPhase::Idle | EndpointPhase::Attaching | EndpointPhase::Failed => Err((
                ndk_binder::EX_ILLEGAL_STATE,
                "Executor has not been attached",
            )),
        }
    }
}

fn binder_class() -> *const ndk_binder::AIBinder_Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    *CLASS.get_or_init(|| {
        // SAFETY: `INTERFACE_DESCRIPTOR` 为静态以 NUL 结尾的 C 字符串；
        // `on_create` / `on_destroy` / `on_transact` 符合 NDK API 29 回调签名。
        let clazz = unsafe {
            ndk_binder::AIBinder_Class_define(
                INTERFACE_DESCRIPTOR.as_ptr(),
                on_create,
                on_destroy,
                on_transact,
            )
        };
        assert!(!clazz.is_null(), "AIBinder_Class_define returned null");
        clazz as usize
    }) as *const ndk_binder::AIBinder_Class
}

unsafe extern "C" fn on_create(args: *mut c_void) -> *mut c_void {
    args
}

unsafe extern "C" fn on_destroy(user_data: *mut c_void) {
    if !user_data.is_null() {
        // SAFETY: `user_data` 由 `create_endpoint` 经 `Box::into_raw` 创建，
        // NDK Binder 保证 `on_destroy` 在强引用归零时至多调用一次。
        unsafe { drop(Box::from_raw(user_data.cast::<EndpointState>())) };
    }
}

unsafe extern "C" fn on_transact(
    binder: *mut ndk_binder::AIBinder,
    code: u32,
    input: *const ndk_binder::AParcel,
    output: *mut ndk_binder::AParcel,
) -> i32 {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `binder` 由本模块的 `binder_class()` 创建，`user_data` 指向存活的 `EndpointState`。
        let user_data = unsafe { ndk_binder::AIBinder_getUserData(binder) };
        if user_data.is_null() {
            return ndk_binder::STATUS_BAD_VALUE;
        }
        // SAFETY: `EndpointState` 的生命周期由 `AIBinder` 强引用保障，在 `on_transact` 返回前不会销毁。
        let state = unsafe { &*user_data.cast::<EndpointState>() };

        // SAFETY: `AIBinder_getCallingUid` 在 Binder 事务线程内返回发起方 UID。
        let calling_uid = unsafe { ndk_binder::AIBinder_getCallingUid() };
        if calling_uid != state.trusted_uid {
            return write_exception(
                output,
                ndk_binder::EX_SECURITY,
                &format!("unauthorized caller uid {calling_uid}"),
            );
        }

        match code {
            TX_ATTACH => handle_attach(state, input, output),
            TX_CREATE_THREAD => handle_create_thread(state, input, output),
            TX_START_THREAD => handle_start_thread(state, input, output),
            _ => ndk_binder::STATUS_UNKNOWN_TRANSACTION,
        }
    }));

    match result {
        Ok(status) => status,
        Err(_) => {
            log::error!("executor binder transaction panicked: code={code}");
            ndk_binder::STATUS_FAILED_TRANSACTION
        }
    }
}

fn handle_attach(
    state: &EndpointState,
    input: *const ndk_binder::AParcel,
    output: *mut ndk_binder::AParcel,
) -> i32 {
    let config = match read_byte_array(input) {
        Ok(bytes) => bytes,
        Err(status) => return status,
    };
    let memory = match read_owned_fd(input) {
        Ok(fd) => fd,
        Err(status) => return status,
    };
    let control = match read_owned_fd(input) {
        Ok(fd) => fd,
        Err(status) => return status,
    };
    let kill = match read_owned_fd(input) {
        Ok(fd) => fd,
        Err(status) => return status,
    };

    let decoded = match Bootstrap::decode(config.as_slice()) {
        Ok(bootstrap) => bootstrap,
        Err(error) => {
            return write_exception(
                output,
                ndk_binder::EX_ILLEGAL_ARGUMENT,
                &format!("invalid ExecutorBootstrap: {error}"),
            );
        }
    };
    if decoded.maximum_threads != state.max_threads {
        return write_exception(
            output,
            ndk_binder::EX_ILLEGAL_ARGUMENT,
            &format!(
                "maximumThreads mismatch: got {}, expected {}",
                decoded.maximum_threads, state.max_threads
            ),
        );
    }

    {
        let mut phase = state
            .phase
            .lock()
            .expect("executor endpoint state poisoned");
        match *phase {
            EndpointPhase::Idle => *phase = EndpointPhase::Attaching,
            EndpointPhase::Attaching | EndpointPhase::Attached(_) | EndpointPhase::Failed => {
                return write_exception(
                    output,
                    ndk_binder::EX_ILLEGAL_STATE,
                    "Executor already attached",
                );
            }
        }
    }

    let attached = Executor::attach(
        config,
        vec![memory, control, kill],
        state.trusted_uid,
        Some(state.cache_directory.clone()),
    );
    match attached {
        Ok(executor) => {
            let ready = executor.ready();
            {
                let mut phase = state
                    .phase
                    .lock()
                    .expect("executor endpoint state poisoned");
                *phase = EndpointPhase::Attached(executor);
            }
            let status = write_ok_status(output);
            if status != ndk_binder::STATUS_OK {
                return status;
            }
            write_byte_array(output, &ready)
        }
        Err(error) => {
            {
                let mut phase = state
                    .phase
                    .lock()
                    .expect("executor endpoint state poisoned");
                *phase = EndpointPhase::Failed;
            }
            write_io_error(output, error)
        }
    }
}

fn handle_create_thread(
    state: &EndpointState,
    input: *const ndk_binder::AParcel,
    output: *mut ndk_binder::AParcel,
) -> i32 {
    let mut sysmsg_id: u32 = 0;
    // SAFETY: `input` 是当前事务的有效只读 Parcel。
    let status = unsafe { ndk_binder::AParcel_readUint32(input, &mut sysmsg_id) };
    if status != ndk_binder::STATUS_OK {
        return status;
    }
    let interrupt = match read_owned_fd(input) {
        Ok(fd) => fd,
        Err(status) => return status,
    };
    let executor = match state.executor() {
        Ok(executor) => executor,
        Err((code, msg)) => return write_exception(output, code, msg),
    };
    match executor.create(sysmsg_id, interrupt) {
        Ok(tid) => {
            let status = write_ok_status(output);
            if status != ndk_binder::STATUS_OK {
                return status;
            }
            // SAFETY: `output` 是当前事务的有效可写 Parcel。
            unsafe { ndk_binder::AParcel_writeInt32(output, tid) }
        }
        Err(error) => write_io_error(output, error),
    }
}

fn handle_start_thread(
    state: &EndpointState,
    input: *const ndk_binder::AParcel,
    output: *mut ndk_binder::AParcel,
) -> i32 {
    let mut sysmsg_id: u32 = 0;
    // SAFETY: `input` 是当前事务的有效只读 Parcel。
    let status = unsafe { ndk_binder::AParcel_readUint32(input, &mut sysmsg_id) };
    if status != ndk_binder::STATUS_OK {
        return status;
    }
    let executor = match state.executor() {
        Ok(executor) => executor,
        Err((code, msg)) => return write_exception(output, code, msg),
    };
    match executor.start(sysmsg_id) {
        Ok(()) => write_ok_status(output),
        Err(error) => write_io_error(output, error),
    }
}

unsafe extern "C" fn vec_byte_allocator(
    array_data: *mut c_void,
    length: i32,
    out_buffer: *mut *mut i8,
) -> bool {
    if length < 0 {
        return false;
    }
    // SAFETY: `array_data` 由 `read_byte_array` 传入，指向栈上的 `Vec<u8>`。
    let vec = unsafe { &mut *array_data.cast::<Vec<u8>>() };
    let len = length as usize;
    vec.clear();
    if vec.try_reserve_exact(len).is_err() {
        return false;
    }
    vec.resize(len, 0);
    // SAFETY: `out_buffer` 由 `AParcel_readByteArray` 提供非空输出槽。
    unsafe {
        *out_buffer = vec.as_mut_ptr().cast::<i8>();
    }
    true
}

fn read_byte_array(parcel: *const ndk_binder::AParcel) -> Result<Vec<u8>, i32> {
    let mut bytes = Vec::new();
    // SAFETY: `parcel` 有效，`&mut bytes` 在同步调用期间保持有效且由 `vec_byte_allocator` 填充。
    let status = unsafe {
        ndk_binder::AParcel_readByteArray(
            parcel,
            (&raw mut bytes).cast::<c_void>(),
            vec_byte_allocator,
        )
    };
    if status != ndk_binder::STATUS_OK {
        return Err(status);
    }
    Ok(bytes)
}

fn write_byte_array(parcel: *mut ndk_binder::AParcel, bytes: &[u8]) -> i32 {
    let Ok(len) = i32::try_from(bytes.len()) else {
        return ndk_binder::STATUS_BAD_VALUE;
    };
    let ptr = if bytes.is_empty() {
        ptr::NonNull::<i8>::dangling().as_ptr()
    } else {
        bytes.as_ptr().cast::<i8>()
    };
    // SAFETY: `parcel` 有效；非空时 `ptr` 指向 `len` 字节有效只读切片，空切片时 `len == 0`。
    unsafe { ndk_binder::AParcel_writeByteArray(parcel, ptr, len) }
}

fn read_owned_fd(parcel: *const ndk_binder::AParcel) -> Result<OwnedFd, i32> {
    let mut raw_fd: c_int = -1;
    // SAFETY: `parcel` 有效；`AParcel_readParcelFileDescriptor` 移交新 dup 出的 FD 所有权。
    let status = unsafe { ndk_binder::AParcel_readParcelFileDescriptor(parcel, &mut raw_fd) };
    if status != ndk_binder::STATUS_OK {
        return Err(status);
    }
    if raw_fd < 0 {
        return Err(ndk_binder::STATUS_BAD_VALUE);
    }
    // SAFETY: `raw_fd` 是 `AParcel_readParcelFileDescriptor` 新分配的独占合法 FD。
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    if rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC).is_err() {
        return Err(ndk_binder::STATUS_BAD_VALUE);
    }
    Ok(fd)
}

fn write_ok_status(parcel: *mut ndk_binder::AParcel) -> i32 {
    // SAFETY: `AStatus_newOk` 返回堆分配的 `AStatus`，写出后立即释放。
    unsafe {
        let status = ndk_binder::AStatus_newOk();
        let rc = ndk_binder::AParcel_writeStatusHeader(parcel, status);
        ndk_binder::AStatus_delete(status);
        rc
    }
}

fn write_exception(parcel: *mut ndk_binder::AParcel, exception: i32, message: &str) -> i32 {
    let sanitized = message.replace('\0', " ");
    let c_msg = CString::new(sanitized).unwrap_or_else(|_| c"shim binder error".to_owned());
    // SAFETY: `c_msg` 为以 NUL 结尾的有效 C 字符串；创建的 `AStatus` 在写出后立即释放。
    unsafe {
        let status = ndk_binder::AStatus_fromExceptionCodeWithMessage(exception, c_msg.as_ptr());
        let rc = ndk_binder::AParcel_writeStatusHeader(parcel, status);
        ndk_binder::AStatus_delete(status);
        rc
    }
}

fn write_io_error(parcel: *mut ndk_binder::AParcel, error: io::Error) -> i32 {
    let exception = match error.kind() {
        io::ErrorKind::InvalidInput => ndk_binder::EX_ILLEGAL_ARGUMENT,
        _ => ndk_binder::EX_ILLEGAL_STATE,
    };
    write_exception(parcel, exception, &format!("shim: {error}"))
}

fn read_jni_string(env: *mut jni::JniEnv, value: jni::JString) -> Option<String> {
    if env.is_null() || value.is_null() {
        return None;
    }
    // SAFETY: `env` 是当前 JNI 调用线程的有效 `JNIEnv*`，`value` 为非空 `jstring`；
    // 槽位 169/170 为 JNI 规范冻结的 `GetStringUTFChars` / `ReleaseStringUTFChars`。
    unsafe {
        let vtable = *env;
        if vtable.is_null() {
            return None;
        }
        let raw_get = *vtable.add(jni::GET_STRING_UTF_CHARS_SLOT);
        let raw_release = *vtable.add(jni::RELEASE_STRING_UTF_CHARS_SLOT);
        if raw_get.is_null() || raw_release.is_null() {
            return None;
        }
        let get_utf: jni::GetStringUtfCharsFn = std::mem::transmute(raw_get);
        let release_utf: jni::ReleaseStringUtfCharsFn = std::mem::transmute(raw_release);
        let chars: *const c_char = get_utf(env, value, ptr::null_mut());
        if chars.is_null() {
            return None;
        }
        let text = CStr::from_ptr(chars).to_string_lossy().into_owned();
        release_utf(env, value, chars);
        Some(text)
    }
}

/// 由 `com.github.rosetta.sys.core.ExecutorNative.nativeCreateEndpoint` 调用。
///
/// 创建一个 NDK `AIBinder`，转换为 Java `android.os.IBinder` 后释放本地强引用，
/// 让 Java `IBinder` 独占唯一强引用（WorkerService 返回给父 Sentry 进程）。
///
/// # Safety
/// 必须由 ART JNI 按 `ExecutorNative.nativeCreateEndpoint(int, int, String)` 签名调用，
/// 传入有效的 `env` 与非空 `cache_dir` 字符串。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_com_github_rosetta_sys_core_ExecutorNative_nativeCreateEndpoint(
    env: *mut jni::JniEnv,
    _clazz: jni::JClass,
    max_threads: jni::JInt,
    trusted_uid: jni::JInt,
    cache_dir: jni::JString,
) -> jni::JObject {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if env.is_null() || max_threads <= 0 || trusted_uid < 0 {
            return ptr::null_mut();
        }
        let Some(cache_dir) = read_jni_string(env, cache_dir) else {
            return ptr::null_mut();
        };
        let state = Box::new(EndpointState::new(
            max_threads as u32,
            trusted_uid as u32,
            PathBuf::from(cache_dir),
        ));
        let user_data = Box::into_raw(state).cast::<c_void>();
        // SAFETY: `binder_class()` 返回有效类定义；`AIBinder_new` 接管 `user_data`（失败时不会调用 on_destroy）。
        let binder = unsafe { ndk_binder::AIBinder_new(binder_class(), user_data) };
        if binder.is_null() {
            // SAFETY: `AIBinder_new` 返回 null 时未接管 `user_data`，需手动回收。
            unsafe { drop(Box::from_raw(user_data.cast::<EndpointState>())) };
            return ptr::null_mut();
        }
        // SAFETY: `env` 与 `binder` 均有效；`AIBinder_toJavaBinder` 持有新强引用后，
        // 立刻 `AIBinder_decStrong` 释放 `AIBinder_new` 赋予的本地强引用。
        unsafe {
            let obj = ndk_binder::AIBinder_toJavaBinder(env, binder);
            ndk_binder::AIBinder_decStrong(binder);
            obj
        }
    }));

    result.unwrap_or(ptr::null_mut())
}
