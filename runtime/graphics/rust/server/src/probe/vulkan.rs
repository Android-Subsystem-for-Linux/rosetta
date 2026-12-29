//! Hardware Vulkan >= 1.1 and Mesa Zink capability probe powered by `ash`.

use std::ffi::{CStr, CString};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;

use ash::{Device, Entry, Instance, StaticFn, vk};
use asl_ndk_compat::ahb::OwnedAhb;
use log::{info, warn};
use ndk_sys::{AHardwareBuffer_Format, AHardwareBuffer_UsageFlags};

use crate::bridge::set_vulkan_loader;
use crate::pixel::{
    REQUIRED_HOST_VULKAN_AHB_EXTENSIONS, REQUIRED_HOST_VULKAN_COMMON_EXTENSIONS,
    REQUIRED_HOST_VULKAN_DMABUF_EXTENSIONS, VK_API_VERSION_1_2, VulkanExternalMemoryCapabilities,
    VulkanExternalMemoryMode, VulkanZinkFeatures, format_vk_api_version,
    select_external_memory_mode, validate_hardware_vulkan_device, validate_zink_capable,
};
use asl_adrenotools::{
    AdrenotoolsVulkanLoader, CustomDriverLocation, locate_stored_zip_entry,
    open_libvulkan as open_adrenotools_vulkan, proc_maps_contains_file,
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
    pub external_memory_mode: VulkanExternalMemoryMode,
}

struct InstanceGuard(Instance);
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `Entry::create_instance` and has no child objects left.
        unsafe { self.0.destroy_instance(None) };
    }
}

struct DeviceGuard(Device);
impl Drop for DeviceGuard {
    fn drop(&mut self) {
        // SAFETY: All child images and memory allocations drop before `DeviceGuard`.
        unsafe { self.0.destroy_device(None) };
    }
}

struct ProbeImageGuard<'a>(&'a Device, vk::Image);
impl Drop for ProbeImageGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.1` was created on `self.0` and is no longer referenced after drop.
        unsafe { self.0.destroy_image(self.1, None) };
    }
}

struct ProbeMemoryGuard<'a>(&'a Device, vk::DeviceMemory);
impl Drop for ProbeMemoryGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.1` was allocated on `self.0` and is freed before the image and device.
        unsafe { self.0.free_memory(self.1, None) };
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
        let (loader, expected) = open_custom_vulkan_loader(cfg)?;
        let static_fn = StaticFn::load_checked(|_| loader.get_instance_proc_addr.as_ptr())
            .map_err(|e| format!("custom Vulkan driver missing vkGetInstanceProcAddr: {e}"))?;
        // SAFETY: `loader` stays alive across `probe_with_entry` (and is transferred for process
        // lifetime on success) and exports Android `libvulkan.so`'s valid `vkGetInstanceProcAddr`.
        let entry = unsafe { Entry::from_static_fn(static_fn) };
        let selected = match probe_with_entry(&entry, Some(&expected)) {
            Ok(selected) => selected,
            Err(reason) => {
                set_vulkan_loader(None);
                return Err(format!(
                    "custom Vulkan driver '{}' failed probe: {reason}",
                    cfg.driver_path
                ));
            }
        };
        // Keep the isolated `libvulkan.so` handle alive for gfxstream's process lifetime so it
        // reuses the exact linker namespace without opening a second instance.
        set_vulkan_loader(Some(loader.into_raw()));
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

struct ExpectedDriverMapping<'a> {
    driver_path: &'a str,
    dev_id: u64,
    ino: u64,
    offset_range: Option<(u64, u64)>,
}

fn open_custom_vulkan_loader(
    cfg: &NativeVulkanDriver,
) -> Result<(AdrenotoolsVulkanLoader, ExpectedDriverMapping<'_>), String> {
    if cfg.hook_lib_dir.is_empty() {
        return Err("custom Vulkan driver requires non-empty hook_lib_dir".into());
    }
    let (driver_dir, driver_name, location) = split_custom_vulkan_driver_path(&cfg.driver_path)?;
    let (dev_id, ino, offset_range) = match location {
        CustomDriverLocation::RegularFile(ref file_path) => {
            let meta = std::fs::metadata(file_path).map_err(|e| {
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
            (meta.dev(), meta.ino(), None)
        }
        CustomDriverLocation::ApkEntry {
            ref apk_path,
            ref entry_path,
        } => {
            let meta = std::fs::metadata(apk_path).map_err(|e| {
                format!(
                    "custom Vulkan driver APK '{}' unavailable: {e}",
                    apk_path.display()
                )
            })?;
            if !meta.is_file() {
                return Err(format!(
                    "custom Vulkan driver APK '{}' is not a regular file",
                    apk_path.display()
                ));
            }
            let range = locate_stored_zip_entry(apk_path, entry_path).map_err(|e| {
                format!(
                    "custom Vulkan driver '{}' ZIP entry invalid: {e}",
                    cfg.driver_path
                )
            })?;
            (meta.dev(), meta.ino(), Some(range.as_range()))
        }
    };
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
    Ok((
        loader,
        ExpectedDriverMapping {
            driver_path: &cfg.driver_path,
            dev_id,
            ino,
            offset_range,
        },
    ))
}

fn verify_custom_driver_mapped(expected: &ExpectedDriverMapping<'_>) -> Result<(), String> {
    let dev_major = u64::from(rustix::fs::major(expected.dev_id));
    let dev_minor = u64::from(rustix::fs::minor(expected.dev_id));
    let maps = std::fs::read_to_string("/proc/self/maps")
        .map_err(|e| format!("read /proc/self/maps to verify custom driver: {e}"))?;
    if !proc_maps_contains_file(
        &maps,
        dev_major,
        dev_minor,
        expected.ino,
        expected.offset_range,
    ) {
        return match expected.offset_range {
            Some((start, end)) => Err(format!(
                "driver '{}' (dev={dev_major:x}:{dev_minor:x}, ino={}, offset=0x{start:x}..0x{end:x}) was not mapped into process (loader fell back to system driver)",
                expected.driver_path, expected.ino
            )),
            None => Err(format!(
                "driver '{}' (dev={dev_major:x}:{dev_minor:x}, ino={}) was not mapped into process (loader fell back to system driver)",
                expected.driver_path, expected.ino
            )),
        };
    }
    Ok(())
}

fn probe_with_entry(
    entry: &Entry,
    expected_driver: Option<&ExpectedDriverMapping<'_>>,
) -> Result<VulkanDeviceInfo, String> {
    let app_info = vk::ApplicationInfo::default()
        .application_name(c"AslGraphicsProbe")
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
    if let Some(expected) = expected_driver {
        verify_custom_driver_mapped(expected)?;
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
    let graphics_queue_family = queues
        .iter()
        .position(|q| q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
        .map(|i| i as u32);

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
        graphics_queue_family.is_some(),
        &ext_refs,
    ) {
        Ok(ext_caps) => {
            let queue_family = graphics_queue_family.expect("validated graphics queue exists");
            let external_memory_mode =
                probe_external_memory_mode(instance, phys, queue_family, &device_name, ext_caps)?;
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
                "host Vulkan probe: selected hardware dev[{idx}] '{device_name}' (API {api_version_string}, {} extensions, zink_capable={zink_capable}, external_memory_mode={external_memory_mode:?})",
                ext_refs.len()
            );
            Ok(VulkanDeviceInfo {
                device_index: idx,
                device_name,
                api_version_string,
                zink_capable,
                external_memory_mode,
            })
        }
        Err(reason) => {
            info!("host Vulkan probe: skipping dev[{idx}] ({reason})");
            Err(reason)
        }
    }
}

fn probe_external_memory_mode(
    instance: &Instance,
    phys: vk::PhysicalDevice,
    queue_family: u32,
    device_name: &str,
    caps: VulkanExternalMemoryCapabilities,
) -> Result<VulkanExternalMemoryMode, String> {
    let mut errors = Vec::new();
    let mut ahb_ok = false;
    if caps.supports_ahb {
        match probe_ahb_image_import(instance, phys, queue_family) {
            Ok(()) => ahb_ok = true,
            Err(err) => {
                warn!("host Vulkan probe: dev '{device_name}' AHB import probe failed ({err})");
                errors.push(format!("AHB: {err}"));
            }
        }
    }
    if ahb_ok {
        return select_external_memory_mode(caps, true, false);
    }

    let mut dmabuf_ok = false;
    if caps.supports_dmabuf {
        match probe_dmabuf_image_export(instance, phys, queue_family) {
            Ok(()) => {
                info!("host Vulkan probe: dev '{device_name}' using DmaBuf external memory mode");
                dmabuf_ok = true;
            }
            Err(err) => {
                warn!("host Vulkan probe: dev '{device_name}' DmaBuf export probe failed ({err})");
                errors.push(format!("DmaBuf: {err}"));
            }
        }
    }
    select_external_memory_mode(caps, ahb_ok, dmabuf_ok).map_err(|base| {
        if errors.is_empty() {
            base
        } else {
            format!("{base} ({})", errors.join("; "))
        }
    })
}

fn create_probe_device(
    instance: &Instance,
    phys: vk::PhysicalDevice,
    queue_family: u32,
    extra_extensions: &[&str],
) -> Result<DeviceGuard, String> {
    let ext_cstrs: Vec<CString> = REQUIRED_HOST_VULKAN_COMMON_EXTENSIONS
        .iter()
        .chain(extra_extensions.iter())
        .map(|ext| CString::new(*ext).expect("static Vulkan extension name"))
        .collect();
    let ext_ptrs: Vec<*const std::ffi::c_char> = ext_cstrs.iter().map(|s| s.as_ptr()).collect();
    let priorities = [1.0f32];
    let queue_ci = vk::DeviceQueueCreateInfo::default()
        .queue_family_index(queue_family)
        .queue_priorities(&priorities);
    let queue_cis = [queue_ci];
    let dev_ci = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queue_cis)
        .enabled_extension_names(&ext_ptrs);
    // SAFETY: `queue_cis`, `priorities`, and `ext_ptrs` stay alive during `create_device`.
    let device = unsafe { instance.create_device(phys, &dev_ci, None) }
        .map_err(|err| format!("vkCreateDevice failed ({err})"))?;
    Ok(DeviceGuard(device))
}

fn create_probe_image(
    device: &Device,
    handle_type: vk::ExternalMemoryHandleTypeFlags,
) -> Result<ProbeImageGuard<'_>, String> {
    let mut ext_img = vk::ExternalMemoryImageCreateInfo::default().handle_types(handle_type);
    let img_ci = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::R8G8B8A8_UNORM)
        .extent(vk::Extent3D {
            width: 64,
            height: 64,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_img);
    // SAFETY: `img_ci` and chained `ext_img` stay alive during `create_image`.
    let image = unsafe { device.create_image(&img_ci, None) }
        .map_err(|err| format!("vkCreateImage failed ({err})"))?;
    Ok(ProbeImageGuard(device, image))
}

fn probe_ahb_image_import(
    instance: &Instance,
    phys: vk::PhysicalDevice,
    queue_family: u32,
) -> Result<(), String> {
    let base_usage = AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER.0
        | AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE.0;
    let overlay_usage =
        base_usage | AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY.0;
    let format = AHardwareBuffer_Format::AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM.0;
    let ahb = OwnedAhb::allocate(64, 64, format, overlay_usage)
        .or_else(|_| OwnedAhb::allocate(64, 64, format, base_usage))
        .map_err(|err| format!("AHardwareBuffer_allocate failed ({err})"))?;

    let device = create_probe_device(
        instance,
        phys,
        queue_family,
        &REQUIRED_HOST_VULKAN_AHB_EXTENSIONS,
    )?;
    let image = create_probe_image(
        &device.0,
        vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID,
    )?;
    // SAFETY: `image.1` is a valid image owned by `device.0`.
    let img_reqs = unsafe { device.0.get_image_memory_requirements(image.1) };
    let ahb_ext =
        ash::android::external_memory_android_hardware_buffer::Device::new(instance, &device.0);
    let mut ahb_props = vk::AndroidHardwareBufferPropertiesANDROID::default();
    // SAFETY: `ahb` stays alive and `ahb_props` is valid stack storage.
    unsafe { ahb_ext.get_android_hardware_buffer_properties(ahb.as_ptr().cast(), &mut ahb_props) }
        .map_err(|err| format!("vkGetAndroidHardwareBufferPropertiesANDROID failed ({err})"))?;

    let image_bits = if img_reqs.memory_type_bits != 0 {
        img_reqs.memory_type_bits
    } else {
        ahb_props.memory_type_bits
    };
    let combined_bits = ahb_props.memory_type_bits & image_bits;
    if combined_bits == 0 {
        return Err(format!(
            "no common memory type for AHB (0x{:x}) and image (0x{:x})",
            ahb_props.memory_type_bits, img_reqs.memory_type_bits
        ));
    }

    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image.1);
    let mut import_ahb =
        vk::ImportAndroidHardwareBufferInfoANDROID::default().buffer(ahb.as_ptr().cast());
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(ahb_props.allocation_size)
        .memory_type_index(combined_bits.trailing_zeros())
        .push_next(&mut dedicated)
        .push_next(&mut import_ahb);
    // SAFETY: `ahb`, `dedicated`, and `import_ahb` remain live during `allocate_memory`.
    let memory = unsafe { device.0.allocate_memory(&alloc_info, None) }
        .map_err(|err| format!("vkAllocateMemory(AHB import) failed ({err})"))?;
    let memory = ProbeMemoryGuard(&device.0, memory);
    // SAFETY: `image.1` and `memory.1` belong to `device.0` with dedicated binding at offset 0.
    unsafe { device.0.bind_image_memory(image.1, memory.1, 0) }
        .map_err(|err| format!("vkBindImageMemory(AHB import) failed ({err})"))?;
    Ok(())
}

fn pick_memory_type(mem_props: &vk::PhysicalDeviceMemoryProperties, type_bits: u32) -> Option<u32> {
    if type_bits == 0 {
        return None;
    }
    let count = mem_props.memory_type_count.min(32);
    for i in 0..count {
        if (type_bits & (1u32 << i)) != 0
            && mem_props.memory_types[i as usize]
                .property_flags
                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        {
            return Some(i);
        }
    }
    Some(type_bits.trailing_zeros())
}

fn probe_dmabuf_image_export(
    instance: &Instance,
    phys: vk::PhysicalDevice,
    queue_family: u32,
) -> Result<(), String> {
    let device = create_probe_device(
        instance,
        phys,
        queue_family,
        &REQUIRED_HOST_VULKAN_DMABUF_EXTENSIONS,
    )?;
    let image = create_probe_image(&device.0, vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)?;
    // SAFETY: `image.1` is a valid image owned by `device.0`.
    let img_reqs = unsafe { device.0.get_image_memory_requirements(image.1) };
    // SAFETY: `phys` was enumerated from `instance`.
    let mem_props = unsafe { instance.get_physical_device_memory_properties(phys) };
    let mem_type = pick_memory_type(&mem_props, img_reqs.memory_type_bits)
        .ok_or_else(|| "no compatible memory type for DMA-BUF image".to_string())?;

    let mut export_ai = vk::ExportMemoryAllocateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image.1);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(img_reqs.size)
        .memory_type_index(mem_type)
        .push_next(&mut export_ai)
        .push_next(&mut dedicated);
    // SAFETY: `export_ai` and `dedicated` remain live during `allocate_memory`.
    let memory = unsafe { device.0.allocate_memory(&alloc_info, None) }
        .map_err(|err| format!("vkAllocateMemory(DMA_BUF export) failed ({err})"))?;
    let memory = ProbeMemoryGuard(&device.0, memory);
    // SAFETY: `image.1` and `memory.1` belong to `device.0` with dedicated binding at offset 0.
    unsafe { device.0.bind_image_memory(image.1, memory.1, 0) }
        .map_err(|err| format!("vkBindImageMemory(DMA_BUF export) failed ({err})"))?;

    let fd_ext = ash::khr::external_memory_fd::Device::new(instance, &device.0);
    let get_fd_info = vk::MemoryGetFdInfoKHR::default()
        .memory(memory.1)
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    // SAFETY: `memory.1` was allocated with `DMA_BUF_EXT` export info.
    let raw_fd = unsafe { fd_ext.get_memory_fd(&get_fd_info) }
        .map_err(|err| format!("vkGetMemoryFdKHR(DMA_BUF) failed ({err})"))?;
    if raw_fd < 0 {
        return Err(format!(
            "vkGetMemoryFdKHR(DMA_BUF) returned invalid fd {raw_fd}"
        ));
    }
    // SAFETY: `vkGetMemoryFdKHR` transfers ownership of `raw_fd` to the caller.
    let _fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    Ok(())
}
