//! Hardware Vulkan >= 1.1 and Mesa Zink capability probe powered by `ash`.

use std::ffi::{CStr, CString};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use ash::{Entry, Instance, StaticFn, vk};
use log::{info, warn};

use crate::bridge::set_vulkan_loader;
use crate::pixel::{
    VK_API_VERSION_1_2, VulkanZinkFeatures, format_vk_api_version, validate_hardware_vulkan_device,
    validate_zink_capable,
};
use asl_adrenotools::{
    AdrenotoolsVulkanLoader, open_libvulkan as open_adrenotools_vulkan, proc_maps_contains_file,
    split_custom_vulkan_driver_path,
};

#[derive(Clone, Debug, uniffi::Record)]
pub struct NativeVulkanDriver {
    pub driver_path: String,
    pub hook_lib_dir: String,
}

#[derive(Clone, Debug)]
pub struct VulkanDeviceInfo {
    pub device_index: u32,
    pub device_name: String,
    pub api_version_string: String,
    pub zink_capable: bool,
}

struct InstanceGuard(Instance);
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `Entry::create_instance` and has no child objects left.
        unsafe { self.0.destroy_instance(None) };
    }
}

/// Probes Android's Vulkan loader for a real hardware Vulkan >= 1.1 GPU supporting AHB external
/// memory interop.
///
/// - When `custom` is `None`, loads system `libvulkan.so` via `ash::Entry::load()` and returns
///   `Ok(None)` when no qualifying hardware GPU is available (zero software fallback).
/// - When `custom` is `Some`, opens an isolated `libvulkan.so` redirected to the custom driver via
///   `libadrenotools`, binds `ash::Entry` to its `vkGetInstanceProcAddr`, injects the loader handle
///   into `libgfxstream_backend.so`, and returns `Err` on any failure so broken drivers never
///   silently fall back to the vendor driver.
pub fn probe_hardware_vulkan(
    custom: Option<&NativeVulkanDriver>,
) -> Result<Option<VulkanDeviceInfo>, String> {
    if let Some(cfg) = custom {
        let (loader, dev_id, ino) = open_custom_vulkan_loader(cfg)?;
        let static_fn = match StaticFn::load_checked(|_| loader.get_instance_proc_addr.as_ptr()) {
            Ok(f) => f,
            Err(e) => {
                // SAFETY: `loader.handle` was opened by `open_adrenotools_vulkan` and never published.
                unsafe { libc::dlclose(loader.handle.as_ptr()) };
                return Err(format!(
                    "custom Vulkan driver missing vkGetInstanceProcAddr: {e}"
                ));
            }
        };
        // SAFETY: `loader.handle` stays loaded for the DisplayTrade process lifetime and exports
        // Android `libvulkan.so`'s valid `vkGetInstanceProcAddr`.
        let entry = unsafe { Entry::from_static_fn(static_fn) };
        let selected = match probe_with_entry(&entry, Some((&cfg.driver_path, dev_id, ino))) {
            Ok(selected) => selected,
            Err(reason) => {
                set_vulkan_loader(None);
                // SAFETY: `entry` has no live VkInstance and `loader.handle` was never published.
                unsafe { libc::dlclose(loader.handle.as_ptr()) };
                return Err(format!(
                    "custom Vulkan driver '{}' failed probe: {reason}",
                    cfg.driver_path
                ));
            }
        };
        // Keep `loader.handle` alive for gfxstream's process lifetime so it reuses the exact
        // isolated libvulkan.so instance without creating a second linker namespace.
        set_vulkan_loader(Some(loader.handle));
        return Ok(Some(selected));
    }

    set_vulkan_loader(None);
    // SAFETY: Standard Android system `libvulkan.so` loaded dynamically via `ash`/`libloading`.
    let entry = match unsafe { Entry::load() } {
        Ok(entry) => entry,
        Err(err) => {
            info!("host Vulkan probe: libvulkan.so unavailable ({err}); Vulkan backend disabled");
            return Ok(None);
        }
    };
    match probe_with_entry(&entry, None) {
        Ok(selected) => Ok(Some(selected)),
        Err(reason) => {
            info!("host Vulkan probe: {reason}; Vulkan backend disabled");
            Ok(None)
        }
    }
}

fn open_custom_vulkan_loader(
    cfg: &NativeVulkanDriver,
) -> Result<(AdrenotoolsVulkanLoader, u64, u64), String> {
    if cfg.hook_lib_dir.is_empty() {
        return Err("custom Vulkan driver requires non-empty hook_lib_dir".into());
    }
    let (driver_dir, driver_name) = split_custom_vulkan_driver_path(&cfg.driver_path)?;
    let meta = std::fs::metadata(Path::new(&cfg.driver_path)).map_err(|e| {
        format!(
            "custom Vulkan driver '{}' unavailable: {e}",
            cfg.driver_path
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "custom Vulkan driver '{}' is not a regular file",
            cfg.driver_path
        ));
    }
    let hook_dir_c = CString::new(cfg.hook_lib_dir.as_str())
        .map_err(|_| "custom Vulkan hook_lib_dir contains NUL byte".to_string())?;
    let driver_dir_c = CString::new(driver_dir.as_str())
        .map_err(|_| "custom Vulkan driver directory contains NUL byte".to_string())?;
    let driver_name_c = CString::new(driver_name.as_str())
        .map_err(|_| "custom Vulkan driver filename contains NUL byte".to_string())?;

    info!(
        "host Vulkan probe: loading custom driver '{}' (dir='{}', hook_lib_dir='{}')",
        driver_name, driver_dir, cfg.hook_lib_dir
    );
    let loader =
        open_adrenotools_vulkan(&hook_dir_c, &driver_dir_c, &driver_name_c).ok_or_else(|| {
            format!(
                "adrenotools failed to open custom Vulkan driver '{}' (hook_lib_dir='{}')",
                cfg.driver_path, cfg.hook_lib_dir
            )
        })?;
    Ok((loader, meta.dev(), meta.ino()))
}

fn verify_custom_driver_mapped(driver_path: &str, dev_id: u64, ino: u64) -> Result<(), String> {
    let dev_major = ((dev_id >> 8) & 0xfff) | ((dev_id >> 32) & !0xfff);
    let dev_minor = (dev_id & 0xff) | ((dev_id >> 12) & 0xffff_ff00);
    let maps = std::fs::read_to_string("/proc/self/maps")
        .map_err(|e| format!("read /proc/self/maps to verify custom driver: {e}"))?;
    if !proc_maps_contains_file(&maps, dev_major, dev_minor, ino) {
        return Err(format!(
            "driver '{driver_path}' (dev={dev_major:x}:{dev_minor:x}, ino={ino}) was not mapped into process (loader fell back to system driver)"
        ));
    }
    Ok(())
}

fn probe_with_entry(
    entry: &Entry,
    expected_driver: Option<(&str, u64, u64)>,
) -> Result<VulkanDeviceInfo, String> {
    let app_info = vk::ApplicationInfo::default()
        .application_name(c"AslDisplayProbe")
        .application_version(1)
        .engine_name(c"ASL")
        .engine_version(1)
        .api_version(vk::API_VERSION_1_1);
    let create_info = vk::InstanceCreateInfo::default().application_info(&app_info);

    // SAFETY: `create_info` and `app_info` remain live for the duration of `create_instance`.
    let instance = unsafe { entry.create_instance(&create_info, None) }.map_err(|err| {
        warn!("host Vulkan probe: vkCreateInstance failed ({err})");
        format!("vkCreateInstance failed ({err})")
    })?;
    let guard = InstanceGuard(instance);

    // SAFETY: `guard.0` is a valid live `VkInstance`.
    let devices = unsafe { guard.0.enumerate_physical_devices() }.map_err(|err| {
        warn!("host Vulkan probe: vkEnumeratePhysicalDevices failed ({err})");
        format!("vkEnumeratePhysicalDevices failed ({err})")
    })?;
    if let Some((path, dev_id, ino)) = expected_driver {
        verify_custom_driver_mapped(path, dev_id, ino)?;
    }
    if devices.is_empty() {
        return Err("no physical devices enumerated".into());
    }

    let mut rejections = Vec::new();
    for (idx, phys) in devices.into_iter().enumerate() {
        match inspect_physical_device(&guard.0, idx as u32, phys) {
            Ok(selected) => return Ok(selected),
            Err(reason) => rejections.push(format!("dev[{idx}]: {reason}")),
        }
    }

    Err(format!(
        "no qualifying hardware Vulkan GPU found ({})",
        rejections.join("; ")
    ))
}

fn query_zink_features(
    instance: &Instance,
    phys: vk::PhysicalDevice,
    api_version: u32,
    ext_refs: &[&str],
) -> VulkanZinkFeatures {
    let mut rb2 = vk::PhysicalDeviceRobustness2FeaturesEXT::default();
    let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
    let mut scalar = vk::PhysicalDeviceScalarBlockLayoutFeatures::default();
    let mut feats2 = vk::PhysicalDeviceFeatures2::default();

    if ext_refs.contains(&"VK_EXT_robustness2") || ext_refs.contains(&"VK_KHR_robustness2") {
        feats2 = feats2.push_next(&mut rb2);
    }
    if api_version >= VK_API_VERSION_1_2 || ext_refs.contains(&"VK_KHR_timeline_semaphore") {
        feats2 = feats2.push_next(&mut timeline);
    }
    if api_version >= VK_API_VERSION_1_2 || ext_refs.contains(&"VK_EXT_scalar_block_layout") {
        feats2 = feats2.push_next(&mut scalar);
    }

    // SAFETY: `phys` belongs to `instance` (Vulkan >= 1.1 verified by caller) and every pushed
    // feature struct lives on this stack frame for the duration of the call.
    unsafe { instance.get_physical_device_features2(phys, &mut feats2) };
    VulkanZinkFeatures {
        logic_op: feats2.features.logic_op != 0,
        null_descriptor: rb2.null_descriptor != 0,
        timeline_semaphore: timeline.timeline_semaphore != 0,
        scalar_block_layout: scalar.scalar_block_layout != 0,
    }
}

fn inspect_physical_device(
    instance: &Instance,
    idx: u32,
    phys: vk::PhysicalDevice,
) -> Result<VulkanDeviceInfo, String> {
    // SAFETY: `phys` was enumerated from `instance`.
    let props = unsafe { instance.get_physical_device_properties(phys) };
    // SAFETY: `device_name` is a NUL-terminated fixed-size C string per Vulkan spec.
    let device_name = unsafe { CStr::from_ptr(props.device_name.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let api_version_string = format_vk_api_version(props.api_version);

    // SAFETY: `phys` was enumerated from `instance`.
    let queues = unsafe { instance.get_physical_device_queue_family_properties(phys) };
    let has_graphics = queues
        .iter()
        .any(|q| q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::GRAPHICS));

    // SAFETY: `phys` was enumerated from `instance`.
    let ext_props =
        unsafe { instance.enumerate_device_extension_properties(phys) }.map_err(|err| {
            warn!("host Vulkan probe: dev[{idx}] '{device_name}' extension query failed ({err})");
            format!("'{device_name}' extension query failed ({err})")
        })?;
    let ext_names: Vec<String> = ext_props
        .iter()
        .map(|e| {
            // SAFETY: `extension_name` is NUL-terminated per Vulkan spec.
            unsafe { CStr::from_ptr(e.extension_name.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let ext_refs: Vec<&str> = ext_names.iter().map(String::as_str).collect();

    match validate_hardware_vulkan_device(
        props.device_type.as_raw() as u32,
        &device_name,
        props.api_version,
        has_graphics,
        &ext_refs,
    ) {
        Ok(()) => {
            let zink_feats = query_zink_features(instance, phys, props.api_version, &ext_refs);
            let zink_capable = match validate_zink_capable(props.api_version, &ext_refs, zink_feats)
            {
                Ok(()) => {
                    info!(
                        "host Vulkan probe: dev[{idx}] '{device_name}' is Zink-capable (Mesa Zink available on opt-in)"
                    );
                    true
                }
                Err(reason) => {
                    info!(
                        "host Vulkan probe: dev[{idx}] '{device_name}' not Zink-capable ({reason})"
                    );
                    false
                }
            };
            info!(
                "host Vulkan probe: selected hardware dev[{idx}] '{device_name}' (API {api_version_string}, {} extensions, zink_capable={zink_capable})",
                ext_refs.len()
            );
            Ok(VulkanDeviceInfo {
                device_index: idx,
                device_name,
                api_version_string,
                zink_capable,
            })
        }
        Err(reason) => {
            info!("host Vulkan probe: skipping dev[{idx}] ({reason})");
            Err(reason)
        }
    }
}
