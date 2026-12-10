//! ASL VA-API hardware video decoder driver (`asl_drv_video.so`) over `/dev/video0` V4L2 M2M.

pub mod bitstream;

#[cfg(all(target_os = "linux", not(test)))]
mod driver;
#[cfg(all(target_os = "linux", not(test)))]
mod h264;
#[cfg(all(target_os = "linux", not(test)))]
mod hevc;
#[cfg(all(target_os = "linux", not(test)))]
mod image;
#[cfg(all(target_os = "linux", not(test)))]
mod picture;
#[cfg(all(target_os = "linux", not(test)))]
mod sys;
#[cfg(all(target_os = "linux", not(test)))]
mod v4l2;

#[cfg(all(target_os = "linux", not(test)))]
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

#[cfg(all(target_os = "linux", not(test)))]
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
