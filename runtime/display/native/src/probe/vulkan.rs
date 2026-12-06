//! Dynamic `libvulkan.so` hardware Vulkan >= 1.1 and Mesa Zink capability probe.

use std::ffi::{CStr, c_char, c_void};

use log::{info, warn};

use crate::pixel::{
    VK_API_VERSION_1_1, VK_API_VERSION_1_2, VulkanZinkFeatures, format_vk_api_version,
    validate_hardware_vulkan_device, validate_zink_capable,
};

#[derive(Clone, Debug)]
pub struct VulkanDeviceInfo {
    pub device_index: u32,
    pub device_name: String,
    pub api_version_string: String,
    pub zink_capable: bool,
}

const VK_SUCCESS: i32 = 0;
const VK_STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
const VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2: u32 = 1_000_059_000;
const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES: u32 = 1_000_207_000;
const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SCALAR_BLOCK_LAYOUT_FEATURES: u32 = 1_000_221_000;
const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT: u32 = 1_000_286_000;
const VK_QUEUE_GRAPHICS_BIT: u32 = 0x1;
const VK_FEATURE_LOGIC_OP_INDEX: usize = 8;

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

#[repr(C)]
struct VkPhysicalDeviceFeatures2 {
    s_type: u32,
    p_next: *mut c_void,
    features: [u32; 55],
}

#[repr(C)]
struct VkPhysicalDeviceRobustness2FeaturesExt {
    s_type: u32,
    p_next: *mut c_void,
    robust_buffer_access2: u32,
    robust_image_access2: u32,
    null_descriptor: u32,
}

#[repr(C)]
struct VkPhysicalDeviceSingleBoolFeature {
    s_type: u32,
    p_next: *mut c_void,
    enabled: u32,
}

type PfnVkGetInstanceProcAddr = unsafe extern "C" fn(VkInstance, *const c_char) -> *const c_void;
type PfnVkCreateInstance =
    unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut VkInstance) -> i32;
type PfnVkDestroyInstance = unsafe extern "C" fn(VkInstance, *const c_void);
type PfnVkEnumeratePhysicalDevices =
    unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> i32;
type PfnVkGetPhysicalDeviceProperties =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDevicePropertiesBuf);
type PfnVkGetPhysicalDeviceFeatures2 =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceFeatures2);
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
    // SAFETY: `vkGetPhysicalDeviceFeatures2` is Vulkan 1.1 core (optional fallback for 1.0 loaders).
    let get_features2: Option<PfnVkGetPhysicalDeviceFeatures2> =
        unsafe { load_vk_fn(get_proc, instance, c"vkGetPhysicalDeviceFeatures2") };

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
        if let Some(selected) = inspect_physical_device(
            idx as u32,
            phys,
            get_props,
            get_queues,
            enum_exts,
            get_features2,
        ) {
            return Some(selected);
        }
    }

    info!("host Vulkan probe: no qualifying hardware Vulkan GPU found; Vulkan backend disabled");
    None
}

fn query_zink_features(
    phys: VkPhysicalDevice,
    api_version: u32,
    ext_refs: &[&str],
    get_features2: Option<PfnVkGetPhysicalDeviceFeatures2>,
) -> VulkanZinkFeatures {
    let Some(get_features2) = get_features2 else {
        return VulkanZinkFeatures::default();
    };
    let mut rb2 = VkPhysicalDeviceRobustness2FeaturesExt {
        s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,
        p_next: std::ptr::null_mut(),
        robust_buffer_access2: 0,
        robust_image_access2: 0,
        null_descriptor: 0,
    };
    let mut timeline = VkPhysicalDeviceSingleBoolFeature {
        s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
        p_next: std::ptr::null_mut(),
        enabled: 0,
    };
    let mut scalar = VkPhysicalDeviceSingleBoolFeature {
        s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SCALAR_BLOCK_LAYOUT_FEATURES,
        p_next: std::ptr::null_mut(),
        enabled: 0,
    };
    let mut next: *mut c_void = std::ptr::null_mut();
    if ext_refs.contains(&"VK_EXT_robustness2") || ext_refs.contains(&"VK_KHR_robustness2") {
        rb2.p_next = next;
        next = (&mut rb2 as *mut VkPhysicalDeviceRobustness2FeaturesExt).cast();
    }
    if api_version >= VK_API_VERSION_1_2 || ext_refs.contains(&"VK_KHR_timeline_semaphore") {
        timeline.p_next = next;
        next = (&mut timeline as *mut VkPhysicalDeviceSingleBoolFeature).cast();
    }
    if api_version >= VK_API_VERSION_1_2 || ext_refs.contains(&"VK_EXT_scalar_block_layout") {
        scalar.p_next = next;
        next = (&mut scalar as *mut VkPhysicalDeviceSingleBoolFeature).cast();
    }
    let mut feats2 = VkPhysicalDeviceFeatures2 {
        s_type: VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
        p_next: next,
        features: [0; 55],
    };
    // SAFETY: Every chained struct lives on this stack frame with matching Vulkan `sType`.
    unsafe { get_features2(phys, &mut feats2) };
    VulkanZinkFeatures {
        logic_op: feats2.features[VK_FEATURE_LOGIC_OP_INDEX] != 0,
        null_descriptor: rb2.null_descriptor != 0,
        timeline_semaphore: timeline.enabled != 0,
        scalar_block_layout: scalar.enabled != 0,
    }
}

fn inspect_physical_device(
    idx: u32,
    phys: VkPhysicalDevice,
    get_props: PfnVkGetPhysicalDeviceProperties,
    get_queues: PfnVkGetPhysicalDeviceQueueFamilyProperties,
    enum_exts: PfnVkEnumerateDeviceExtensionProperties,
    get_features2: Option<PfnVkGetPhysicalDeviceFeatures2>,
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
            let zink_feats = query_zink_features(phys, props.api_version, &ext_refs, get_features2);
            let zink_capable = match validate_zink_capable(props.api_version, &ext_refs, zink_feats)
            {
                Ok(()) => {
                    info!(
                        "host Vulkan probe: dev[{idx}] '{device_name}' is Zink-capable (Desktop GL defaults to Mesa Zink)"
                    );
                    true
                }
                Err(reason) => {
                    info!(
                        "host Vulkan probe: dev[{idx}] '{device_name}' not Zink-capable ({reason}); Desktop GL defaults to MobileGlues"
                    );
                    false
                }
            };
            info!(
                "host Vulkan probe: selected hardware dev[{idx}] '{device_name}' (API {api_version_string}, {} extensions, zink_capable={zink_capable})",
                ext_refs.len()
            );
            Some(VulkanDeviceInfo {
                device_index: idx,
                device_name,
                api_version_string,
                zink_capable,
            })
        }
        Err(reason) => {
            info!("host Vulkan probe: skipping dev[{idx}] ({reason})");
            None
        }
    }
}
