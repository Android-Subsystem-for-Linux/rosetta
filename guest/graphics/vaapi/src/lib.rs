//! ASL VA-API hardware video decoder driver (`asl_drv_video.so`) over `/dev/video0` V4L2 M2M.

pub mod bitstream;

#[cfg(target_os = "linux")]
mod driver;
#[cfg(target_os = "linux")]
mod h264;
#[cfg(target_os = "linux")]
mod hevc;
#[cfg(target_os = "linux")]
mod image;
#[cfg(target_os = "linux")]
mod picture;
#[cfg(target_os = "linux")]
mod sys;
#[cfg(target_os = "linux")]
mod v4l2;

#[cfg(target_os = "linux")]
macro_rules! define_va_init {
    ($($fn_name:ident),+ $(,)?) => {
        $(
            /// # Safety
            /// Called by `libva` with a valid `VADriverContextP`.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn $fn_name(ctx: sys::VADriverContextP) -> sys::VAStatus {
                // SAFETY: Forwarding `libva` driver init context.
                unsafe { driver::va_driver_init(ctx) }
            }
        )+
    };
}

#[cfg(target_os = "linux")]
define_va_init!(
    __vaDriverInit_1_10,
    __vaDriverInit_1_11,
    __vaDriverInit_1_12,
    __vaDriverInit_1_13,
    __vaDriverInit_1_14,
    __vaDriverInit_1_15,
    __vaDriverInit_1_16,
    __vaDriverInit_1_17,
    __vaDriverInit_1_18,
    __vaDriverInit_1_19,
    __vaDriverInit_1_20,
    __vaDriverInit_1_21,
    __vaDriverInit_1_22,
    __vaDriverInit_1_23,
    __vaDriverInit_1_24,
    __vaDriverInit_1_25,
);
