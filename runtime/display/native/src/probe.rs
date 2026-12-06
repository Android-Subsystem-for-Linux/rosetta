//! Hardware EGL/GLES capability probe run before initializing gfxstream.
//! Verifies that the device exposes hardware-accelerated OpenGL ES >= 3.2.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};

use log::{info, warn};

use crate::bridge::GpuDeviceInfo;
use crate::pixel::{
    VK_API_VERSION_1_1, format_vk_api_version, is_software_renderer, parse_gles_version,
    validate_hardware_vulkan_device,
};

#[derive(Clone, Debug)]
pub struct VulkanDeviceInfo {
    pub device_index: u32,
    pub device_name: String,
    pub api_version_string: String,
}

type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglSurface = *mut c_void;
type EglContext = *mut c_void;
type EglInt = i32;
type EglBoolean = u32;

const EGL_FALSE: EglBoolean = 0;
const EGL_NONE: EglInt = 0x3038;
const EGL_RED_SIZE: EglInt = 0x3024;
const EGL_GREEN_SIZE: EglInt = 0x3023;
const EGL_BLUE_SIZE: EglInt = 0x3022;
const EGL_ALPHA_SIZE: EglInt = 0x3021;
const EGL_SURFACE_TYPE: EglInt = 0x3033;
const EGL_PBUFFER_BIT: EglInt = 0x0001;
const EGL_RENDERABLE_TYPE: EglInt = 0x3040;
const EGL_OPENGL_ES3_BIT: EglInt = 0x0040;
const EGL_WIDTH: EglInt = 0x3057;
const EGL_HEIGHT: EglInt = 0x3056;
const EGL_CONTEXT_CLIENT_VERSION: EglInt = 0x3098;

const GL_VENDOR: c_uint = 0x1F00;
const GL_RENDERER: c_uint = 0x1F01;
const GL_VERSION: c_uint = 0x1F02;

unsafe extern "C" {
    fn eglGetDisplay(display_id: *mut c_void) -> EglDisplay;
    fn eglInitialize(dpy: EglDisplay, major: *mut EglInt, minor: *mut EglInt) -> EglBoolean;
    fn eglChooseConfig(
        dpy: EglDisplay,
        attrib_list: *const EglInt,
        configs: *mut EglConfig,
        config_size: EglInt,
        num_config: *mut EglInt,
    ) -> EglBoolean;
    fn eglCreatePbufferSurface(
        dpy: EglDisplay,
        config: EglConfig,
        attrib_list: *const EglInt,
    ) -> EglSurface;
    fn eglCreateContext(
        dpy: EglDisplay,
        config: EglConfig,
        share_context: EglContext,
        attrib_list: *const EglInt,
    ) -> EglContext;
    fn eglMakeCurrent(
        dpy: EglDisplay,
        draw: EglSurface,
        read: EglSurface,
        ctx: EglContext,
    ) -> EglBoolean;
    fn eglDestroySurface(dpy: EglDisplay, surface: EglSurface) -> EglBoolean;
    fn eglDestroyContext(dpy: EglDisplay, ctx: EglContext) -> EglBoolean;
    fn eglGetError() -> EglInt;
    fn glGetString(name: c_uint) -> *const c_char;
}

fn read_gl_string(name: c_uint) -> String {
    // SAFETY: Caller has a current EGL/GLES context on this thread.
    let ptr = unsafe { glGetString(name) };
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: `glGetString` returns a static null-terminated UTF-8/ASCII string.
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Probes Android's default EGL display for hardware OpenGL ES >= 3.2 support.
/// Intentionally keeps `EGL_DEFAULT_DISPLAY` initialized for gfxstream reuse in this process.
pub fn probe_hardware_gles32() -> Result<GpuDeviceInfo, String> {
    // SAFETY: `EGL_DEFAULT_DISPLAY` (null) is valid on Android libEGL.so.
    let dpy = unsafe { eglGetDisplay(std::ptr::null_mut()) };
    if dpy.is_null() {
        return Err("eglGetDisplay(EGL_DEFAULT_DISPLAY) returned EGL_NO_DISPLAY".into());
    }

    let mut egl_major: EglInt = 0;
    let mut egl_minor: EglInt = 0;
    // SAFETY: `dpy` is non-null and output pointers are valid stack locals.
    if unsafe { eglInitialize(dpy, &mut egl_major, &mut egl_minor) } == EGL_FALSE {
        // SAFETY: Querying thread-local EGL error code.
        let err = unsafe { eglGetError() };
        return Err(format!("eglInitialize failed (eglError=0x{err:x})"));
    }

    let config_attribs: [EglInt; 13] = [
        EGL_SURFACE_TYPE,
        EGL_PBUFFER_BIT,
        EGL_RENDERABLE_TYPE,
        EGL_OPENGL_ES3_BIT,
        EGL_RED_SIZE,
        8,
        EGL_GREEN_SIZE,
        8,
        EGL_BLUE_SIZE,
        8,
        EGL_ALPHA_SIZE,
        8,
        EGL_NONE,
    ];
    let mut config: EglConfig = std::ptr::null_mut();
    let mut num_configs: c_int = 0;
    // SAFETY: `config_attribs` is EGL_NONE-terminated and `config` has capacity 1.
    let chose = unsafe {
        eglChooseConfig(
            dpy,
            config_attribs.as_ptr(),
            &mut config,
            1,
            &mut num_configs,
        )
    };
    if chose == EGL_FALSE || num_configs < 1 || config.is_null() {
        return Err("host GPU does not expose an RGBA8 OpenGL ES 3.x EGLConfig".into());
    }

    let pbuffer_attribs: [EglInt; 5] = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
    // SAFETY: `dpy` and `config` are valid; `pbuffer_attribs` is EGL_NONE-terminated.
    let surface = unsafe { eglCreatePbufferSurface(dpy, config, pbuffer_attribs.as_ptr()) };
    if surface.is_null() {
        // SAFETY: Querying thread-local EGL error code.
        let err = unsafe { eglGetError() };
        return Err(format!(
            "eglCreatePbufferSurface failed (eglError=0x{err:x})"
        ));
    }

    let ctx_attribs: [EglInt; 3] = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
    // SAFETY: `dpy` and `config` are valid; `ctx_attribs` is EGL_NONE-terminated.
    let ctx = unsafe { eglCreateContext(dpy, config, std::ptr::null_mut(), ctx_attribs.as_ptr()) };
    if ctx.is_null() {
        // SAFETY: `surface` was created above on `dpy`.
        unsafe { eglDestroySurface(dpy, surface) };
        // SAFETY: Querying thread-local EGL error code.
        let err = unsafe { eglGetError() };
        return Err(format!("eglCreateContext(ES3) failed (eglError=0x{err:x})"));
    }

    // SAFETY: `dpy`, `surface`, and `ctx` are all valid handles on this display.
    let bound = unsafe { eglMakeCurrent(dpy, surface, surface, ctx) } != EGL_FALSE;
    let result = if !bound {
        // SAFETY: Querying thread-local EGL error code.
        let err = unsafe { eglGetError() };
        Err(format!("eglMakeCurrent failed (eglError=0x{err:x})"))
    } else {
        let info = GpuDeviceInfo {
            vendor: read_gl_string(GL_VENDOR),
            renderer: read_gl_string(GL_RENDERER),
            version: read_gl_string(GL_VERSION),
        };
        validate_gpu_info(info)
    };

    // SAFETY: Unbind before destroying probe context/surface; keep `dpy` alive for gfxstream.
    unsafe {
        eglMakeCurrent(
            dpy,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        eglDestroyContext(dpy, ctx);
        eglDestroySurface(dpy, surface);
    }
    result
}

fn validate_gpu_info(info: GpuDeviceInfo) -> Result<GpuDeviceInfo, String> {
    if is_software_renderer(&info.renderer) {
        return Err(format!(
            "software GLES renderer is not supported for display acceleration: {} / {} ({})",
            info.vendor, info.renderer, info.version
        ));
    }
    let Some((major, minor)) = parse_gles_version(&info.version) else {
        return Err(format!(
            "unrecognized OpenGL ES version string '{}' on {} / {}",
            info.version, info.vendor, info.renderer
        ));
    };
    if (major, minor) < (3, 2) {
        return Err(format!(
            "display acceleration requires OpenGL ES >= 3.2, found {}.{} on {} / {}",
            major, minor, info.vendor, info.renderer
        ));
    }
    Ok(info)
}

const VK_SUCCESS: i32 = 0;
const VK_STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
const VK_QUEUE_GRAPHICS_BIT: u32 = 0x1;

type VkInstance = *mut c_void;
type VkPhysicalDevice = *mut c_void;

#[repr(C)]
struct VkApplicationInfo {
    s_type: u32,
    p_next: *const c_void,
    p_application_name: *const c_char,
    application_version: u32,
    p_engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct VkInstanceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    p_application_info: *const VkApplicationInfo,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
}

#[repr(C, align(8))]
struct VkPhysicalDevicePropertiesBuf {
    api_version: u32,
    driver_version: u32,
    vendor_id: u32,
    device_id: u32,
    device_type: u32,
    device_name: [c_char; 256],
    pipeline_cache_uuid: [u8; 16],
    // Covers VkPhysicalDeviceLimits + VkPhysicalDeviceSparseProperties (total spec size = 824 B).
    _tail: [u8; 1024],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VkQueueFamilyProperties {
    queue_flags: u32,
    queue_count: u32,
    timestamp_valid_bits: u32,
    min_image_transfer_granularity: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkExtensionProperties {
    extension_name: [c_char; 256],
    spec_version: u32,
}

type PfnVkGetInstanceProcAddr = unsafe extern "C" fn(VkInstance, *const c_char) -> *const c_void;
type PfnVkCreateInstance =
    unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> i32;
type PfnVkDestroyInstance = unsafe extern "C" fn(VkInstance, *const c_void);
type PfnVkEnumeratePhysicalDevices =
    unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> i32;
type PfnVkGetPhysicalDeviceProperties =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDevicePropertiesBuf);
type PfnVkGetPhysicalDeviceQueueFamilyProperties =
    unsafe extern "C" fn(VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties);
type PfnVkEnumerateDeviceExtensionProperties = unsafe extern "C" fn(
    VkPhysicalDevice,
    *const c_char,
    *mut u32,
    *mut VkExtensionProperties,
) -> i32;

struct DlHandle(*mut c_void);
impl Drop for DlHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Handle came from `libc::dlopen` in `probe_hardware_vulkan`.
            unsafe { libc::dlclose(self.0) };
        }
    }
}

struct VkInstanceGuard {
    instance: VkInstance,
    destroy: PfnVkDestroyInstance,
}
impl Drop for VkInstanceGuard {
    fn drop(&mut self) {
        if !self.instance.is_null() {
            // SAFETY: `instance` was created by `vkCreateInstance` and `destroy` was resolved from it.
            unsafe { (self.destroy)(self.instance, std::ptr::null()) };
        }
    }
}

unsafe fn load_vk_fn<T: Copy>(
    get_proc: PfnVkGetInstanceProcAddr,
    instance: VkInstance,
    name: &'static CStr,
) -> Option<T> {
    // SAFETY: Caller passes a valid `vkGetInstanceProcAddr` and null-terminated Vulkan symbol name.
    let ptr = unsafe { get_proc(instance, name.as_ptr()) };
    if ptr.is_null() {
        None
    } else {
        // SAFETY: `T` is a Vulkan `extern "C" fn` pointer matching `name`.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }
}

/// Probes Android's `libvulkan.so` dynamically (API 26 safe, no link-time dependency) for a real
/// hardware Vulkan >= 1.1 GPU supporting AHB external memory interop. Returns `None` when only
/// software or incompatible Vulkan devices exist (zero software fallback).
pub fn probe_hardware_vulkan() -> Option<VulkanDeviceInfo> {
    // SAFETY: Standard Android Vulkan loader library name.
    let raw_lib =
        unsafe { libc::dlopen(c"libvulkan.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if raw_lib.is_null() {
        info!("host Vulkan probe: libvulkan.so unavailable; Vulkan backend disabled");
        return None;
    }
    let _lib = DlHandle(raw_lib);

    // SAFETY: `raw_lib` is non-null from `dlopen`.
    let sym = unsafe { libc::dlsym(raw_lib, c"vkGetInstanceProcAddr".as_ptr()) };
    if sym.is_null() {
        warn!("host Vulkan probe: vkGetInstanceProcAddr missing; Vulkan backend disabled");
        return None;
    }
    // SAFETY: `vkGetInstanceProcAddr` has the exact C signature `PfnVkGetInstanceProcAddr`.
    let get_proc: PfnVkGetInstanceProcAddr = unsafe { std::mem::transmute(sym) };

    // SAFETY: Resolving global `vkCreateInstance` with null instance.
    let create_instance: PfnVkCreateInstance =
        unsafe { load_vk_fn(get_proc, std::ptr::null_mut(), c"vkCreateInstance") }?;

    let app_info = VkApplicationInfo {
        s_type: VK_STRUCTURE_TYPE_APPLICATION_INFO,
        p_next: std::ptr::null(),
        p_application_name: c"RosettaDisplayProbe".as_ptr(),
        application_version: 1,
        p_engine_name: c"Rosetta".as_ptr(),
        engine_version: 1,
        api_version: VK_API_VERSION_1_1,
    };
    let create_info = VkInstanceCreateInfo {
        s_type: VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        p_next: std::ptr::null(),
        flags: 0,
        p_application_info: &app_info,
        enabled_layer_count: 0,
        pp_enabled_layer_names: std::ptr::null(),
        enabled_extension_count: 0,
        pp_enabled_extension_names: std::ptr::null(),
    };
    let mut instance: VkInstance = std::ptr::null_mut();
    // SAFETY: Valid stack `VkInstanceCreateInfo` and output pointer.
    let res = unsafe { create_instance(&create_info, std::ptr::null(), &mut instance) };
    if res != VK_SUCCESS || instance.is_null() {
        warn!("host Vulkan probe: vkCreateInstance failed (VkResult={res}); Vulkan disabled");
        return None;
    }

    // SAFETY: `instance` was successfully created above.
    let destroy_instance: PfnVkDestroyInstance =
        unsafe { load_vk_fn(get_proc, instance, c"vkDestroyInstance") }?;
    let _instance_guard = VkInstanceGuard {
        instance,
        destroy: destroy_instance,
    };

    // SAFETY: Resolving instance-level Vulkan 1.0/1.1 core functions.
    let enum_phys: PfnVkEnumeratePhysicalDevices =
        unsafe { load_vk_fn(get_proc, instance, c"vkEnumeratePhysicalDevices") }?;
    // SAFETY: Resolving instance-level Vulkan core function.
    let get_props: PfnVkGetPhysicalDeviceProperties =
        unsafe { load_vk_fn(get_proc, instance, c"vkGetPhysicalDeviceProperties") }?;
    // SAFETY: Resolving instance-level Vulkan core function.
    let get_queues: PfnVkGetPhysicalDeviceQueueFamilyProperties = unsafe {
        load_vk_fn(
            get_proc,
            instance,
            c"vkGetPhysicalDeviceQueueFamilyProperties",
        )
    }?;
    // SAFETY: Resolving instance-level Vulkan core function.
    let enum_exts: PfnVkEnumerateDeviceExtensionProperties =
        unsafe { load_vk_fn(get_proc, instance, c"vkEnumerateDeviceExtensionProperties") }?;

    let mut count = 0u32;
    // SAFETY: Standard Vulkan two-call enumeration pattern.
    if unsafe { enum_phys(instance, &mut count, std::ptr::null_mut()) } != VK_SUCCESS || count == 0
    {
        info!("host Vulkan probe: no physical devices enumerated; Vulkan backend disabled");
        return None;
    }
    let mut devices = vec![std::ptr::null_mut(); count as usize];
    // SAFETY: `devices` has length `count`.
    if unsafe { enum_phys(instance, &mut count, devices.as_mut_ptr()) } != VK_SUCCESS {
        warn!("host Vulkan probe: vkEnumeratePhysicalDevices failed; Vulkan backend disabled");
        return None;
    }
    devices.truncate(count as usize);

    for (idx, &phys) in devices.iter().enumerate() {
        if let Some(selected) =
            inspect_physical_device(idx as u32, phys, get_props, get_queues, enum_exts)
        {
            return Some(selected);
        }
    }

    info!("host Vulkan probe: no qualifying hardware Vulkan GPU found; Vulkan backend disabled");
    None
}

fn inspect_physical_device(
    idx: u32,
    phys: VkPhysicalDevice,
    get_props: PfnVkGetPhysicalDeviceProperties,
    get_queues: PfnVkGetPhysicalDeviceQueueFamilyProperties,
    enum_exts: PfnVkEnumerateDeviceExtensionProperties,
) -> Option<VulkanDeviceInfo> {
    let mut props = std::mem::MaybeUninit::<VkPhysicalDevicePropertiesBuf>::zeroed();
    // SAFETY: Zeroed buffer is >= sizeof(VkPhysicalDeviceProperties) with 8-byte alignment.
    unsafe { get_props(phys, props.as_mut_ptr()) };
    // SAFETY: `vkGetPhysicalDeviceProperties` initializes the struct.
    let props = unsafe { props.assume_init() };
    // SAFETY: `device_name` is a null-terminated 256-byte C string per Vulkan spec.
    let device_name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let api_version_string = format_vk_api_version(props.api_version);

    let mut qcount = 0u32;
    // SAFETY: Two-call query for queue family properties.
    unsafe { get_queues(phys, &mut qcount, std::ptr::null_mut()) };
    let mut queues = vec![VkQueueFamilyProperties::default(); qcount as usize];
    if qcount > 0 {
        // SAFETY: `queues` has length `qcount`.
        unsafe { get_queues(phys, &mut qcount, queues.as_mut_ptr()) };
    }
    let has_graphics = queues
        .iter()
        .any(|q| q.queue_count > 0 && (q.queue_flags & VK_QUEUE_GRAPHICS_BIT) != 0);

    let mut ext_count = 0u32;
    // SAFETY: Two-call query for device extensions.
    if unsafe { enum_exts(phys, std::ptr::null(), &mut ext_count, std::ptr::null_mut()) }
        != VK_SUCCESS
    {
        warn!("host Vulkan probe: dev[{idx}] '{device_name}' extension count query failed");
        return None;
    }
    let mut ext_props = vec![
        VkExtensionProperties {
            extension_name: [0; 256],
            spec_version: 0,
        };
        ext_count as usize
    ];
    if ext_count > 0
        // SAFETY: `ext_props` has length `ext_count`.
        && unsafe {
            enum_exts(
                phys,
                std::ptr::null(),
                &mut ext_count,
                ext_props.as_mut_ptr(),
            )
        } != VK_SUCCESS
    {
        warn!("host Vulkan probe: dev[{idx}] '{device_name}' extension list query failed");
        return None;
    }
    ext_props.truncate(ext_count as usize);
    let ext_names: Vec<String> = ext_props
        .iter()
        .map(|e| {
            // SAFETY: `extension_name` is null-terminated per Vulkan spec.
            unsafe { CStr::from_ptr(e.extension_name.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let ext_refs: Vec<&str> = ext_names.iter().map(String::as_str).collect();

    match validate_hardware_vulkan_device(
        props.device_type,
        &device_name,
        props.api_version,
        has_graphics,
        &ext_refs,
    ) {
        Ok(()) => {
            info!(
                "host Vulkan probe: selected hardware dev[{idx}] '{device_name}' (API {api_version_string}, {} extensions)",
                ext_refs.len()
            );
            Some(VulkanDeviceInfo {
                device_index: idx,
                device_name,
                api_version_string,
            })
        }
        Err(reason) => {
            info!("host Vulkan probe: skipping dev[{idx}] ({reason})");
            None
        }
    }
}
