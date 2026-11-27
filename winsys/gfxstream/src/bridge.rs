#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    reason = "bindgen preserves the upstream C++ constants and layout"
)]
pub(crate) mod sys {
    include!(concat!(env!("OUT_DIR"), "/formats.rs"));
}

// SAFETY: bindgen reads both definitions from the same headers included by CXX.
// Its C++ translation unit verifies the size, alignment and trivial ABI.
unsafe impl cxx::ExternType for sys::VirtGpuCapset {
    type Id = cxx::type_id!("VirtGpuCapset");
    type Kind = cxx::kind::Trivial;
}
// SAFETY: the handle contains only the upstream integer OS descriptor and handle type.
unsafe impl cxx::ExternType for sys::VirtGpuExternalHandle {
    type Id = cxx::type_id!("VirtGpuExternalHandle");
    type Kind = cxx::kind::Trivial;
}

#[allow(
    clippy::too_many_arguments,
    reason = "CXX must match the seven arguments of VirtGpuDevice::createResource"
)]
#[cxx::bridge]
pub(crate) mod ffi {
    unsafe extern "C++" {
        include!("window.hpp");
        type VirtGpuCapset = super::sys::VirtGpuCapset;
        type VirtGpuExternalHandle = super::sys::VirtGpuExternalHandle;
        type VirtGpuDevice;
        type VirtGpuResource;
        type VirtGpuResourceMapping;
        #[namespace = "gfxstream"]
        type EmulatedANativeWindow;
        #[namespace = "gfxstream"]
        type EmulatedAHardwareBuffer;
        #[namespace = "winsys"]
        type ClientBuffer;

        #[cxx_name = "createPlatformVirtGpuDevice"]
        fn create_device(capset: VirtGpuCapset, descriptor: i32) -> *mut VirtGpuDevice;
        #[cxx_name = "createResource"]
        fn create_resource(
            self: Pin<&mut VirtGpuDevice>,
            width: u32,
            height: u32,
            stride: u32,
            size: u32,
            format: u32,
            target: u32,
            bind: u32,
        ) -> SharedPtr<VirtGpuResource>;
        fn wait(self: Pin<&mut VirtGpuResource>) -> i32;
        #[cxx_name = "exportBlob"]
        fn export(self: Pin<&mut VirtGpuResource>, handle: &mut VirtGpuExternalHandle) -> i32;
        #[cxx_name = "createMapping"]
        fn map(self: Pin<&mut VirtGpuResource>) -> SharedPtr<VirtGpuResourceMapping>;
        #[cxx_name = "transferFromHost"]
        fn transfer(self: Pin<&mut VirtGpuResource>, x: u32, y: u32, w: u32, h: u32) -> i32;
        #[cxx_name = "asRawPtr"]
        fn data(self: Pin<&mut VirtGpuResourceMapping>) -> *mut u8;

        #[namespace = "winsys"]
        fn new_window(width: u32, height: u32, format: u32) -> *mut EmulatedANativeWindow;
        #[namespace = "winsys"]
        fn new_buffer(
            width: u32,
            height: u32,
            format: u32,
            resource: SharedPtr<VirtGpuResource>,
        ) -> UniquePtr<EmulatedAHardwareBuffer>;
        #[cxx_name = "asEglNativeWindowType"]
        fn handle(self: Pin<&mut EmulatedANativeWindow>) -> usize;
        fn release(self: Pin<&mut EmulatedANativeWindow>);
        #[cxx_name = "asEglClientBuffer"]
        fn handle(self: Pin<&mut EmulatedAHardwareBuffer>) -> *mut ClientBuffer;
        #[cxx_name = "queueBuffer"]
        unsafe fn queue(
            self: Pin<&mut EmulatedANativeWindow>,
            buffer: *mut ClientBuffer,
            fence: i32,
        ) -> i32;
        #[cxx_name = "dequeueBuffer"]
        unsafe fn dequeue(
            self: Pin<&mut EmulatedANativeWindow>,
            buffer: *mut *mut ClientBuffer,
            fence: *mut i32,
        ) -> i32;
    }
    impl UniquePtr<VirtGpuDevice> {}
}
