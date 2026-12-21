//! `cxx.rs` bridge over upstream Google Oboe 1.11.2 (`liboboe.so`).

#[cfg(target_os = "android")]
mod android {
    use cxx::UniquePtr;
    use std::sync::{Mutex, PoisonError};

    mod bridge {
        use super::{InputCallback, OutputCallback};

        #[cxx::bridge(namespace = "asl::oboe")]
        pub(super) mod ffi {
            #[repr(u8)]
            enum SampleFormat {
                Float = 0,
                I16 = 1,
            }

            #[repr(u8)]
            enum HardwareFormat {
                Unspecified = 0,
                I16 = 1,
                Float = 2,
                Other = 3,
            }

            struct StatusOutcome {
                ok: bool,
                error: String,
            }

            struct ValueI32Outcome {
                ok: bool,
                value: i32,
            }

            struct ValueF64Outcome {
                ok: bool,
                value: f64,
            }

            struct OpenOutcome {
                ok: bool,
                error: String,
                stream: UniquePtr<OboeStream>,
            }

            extern "Rust" {
                type OutputCallback;
                type InputCallback;

                fn on_audio_ready_f32(
                    self: &OutputCallback,
                    output: &mut [f32],
                    channels: i32,
                ) -> bool;
                fn on_audio_ready_i16(
                    self: &OutputCallback,
                    output: &mut [i16],
                    channels: i32,
                ) -> bool;
                fn on_error_after_close(self: &OutputCallback, error_code: i32);

                fn on_audio_ready_f32(self: &InputCallback, input: &[f32], channels: i32) -> bool;
                fn on_audio_ready_i16(self: &InputCallback, input: &[i16], channels: i32) -> bool;
                fn on_error_after_close(self: &InputCallback, error_code: i32);
            }

            unsafe extern "C++" {
                include!("bridge.hpp");

                type OboeStream;

                fn error_disconnected_code() -> i32;
                fn open_output_stream(
                    sample_rate: i32,
                    format: SampleFormat,
                    prefer_exclusive: bool,
                    callback: Box<OutputCallback>,
                ) -> OpenOutcome;
                fn open_input_stream(
                    sample_rate: i32,
                    format: SampleFormat,
                    callback: Box<InputCallback>,
                ) -> OpenOutcome;

                fn start(self: Pin<&mut OboeStream>) -> StatusOutcome;
                fn set_performance_hint_enabled(self: Pin<&mut OboeStream>, enabled: bool);
                fn is_performance_hint_enabled(self: &OboeStream) -> bool;
                fn is_exclusive(self: &OboeStream) -> bool;
                fn is_mmap_used(self: Pin<&mut OboeStream>) -> bool;
                fn get_device_id(self: &OboeStream) -> i32;
                fn get_hardware_format(self: &OboeStream) -> HardwareFormat;
                fn get_channel_count(self: &OboeStream) -> i32;
                fn get_sample_rate(self: &OboeStream) -> i32;
                fn get_device_sample_rate(self: &OboeStream) -> i32;
                fn get_frames_per_burst(self: Pin<&mut OboeStream>) -> i32;
                fn get_buffer_size_in_frames(self: &OboeStream) -> i32;
                fn get_buffer_capacity_in_frames(self: &OboeStream) -> i32;
                fn set_buffer_size_in_frames(
                    self: Pin<&mut OboeStream>,
                    requested_frames: i32,
                ) -> ValueI32Outcome;
                fn is_xrun_count_supported(self: &OboeStream) -> bool;
                fn get_xrun_count(self: Pin<&mut OboeStream>) -> ValueI32Outcome;
                fn calculate_latency_millis(self: Pin<&mut OboeStream>) -> ValueF64Outcome;
            }
        }
    }

    use bridge::ffi;

    pub trait CallbackHandler: Send + Sync + 'static {
        fn on_audio_ready_f32(&self, _output: &mut [f32], _channels: usize) -> bool {
            false
        }

        fn on_audio_ready_i16(&self, _output: &mut [i16], _channels: usize) -> bool {
            false
        }

        fn on_error_after_close(&self, error_code: i32);
    }

    struct OutputCallback {
        handler: Box<dyn CallbackHandler>,
    }

    impl OutputCallback {
        fn on_audio_ready_f32(&self, output: &mut [f32], channels: i32) -> bool {
            self.handler
                .on_audio_ready_f32(output, usize::try_from(channels).unwrap_or(0))
        }

        fn on_audio_ready_i16(&self, output: &mut [i16], channels: i32) -> bool {
            self.handler
                .on_audio_ready_i16(output, usize::try_from(channels).unwrap_or(0))
        }

        fn on_error_after_close(&self, error_code: i32) {
            self.handler.on_error_after_close(error_code);
        }
    }

    pub trait InputCallbackHandler: Send + Sync + 'static {
        fn on_audio_ready_f32(&self, _input: &[f32], _channels: usize) -> bool {
            false
        }

        fn on_audio_ready_i16(&self, _input: &[i16], _channels: usize) -> bool {
            false
        }

        fn on_error_after_close(&self, error_code: i32);
    }

    struct InputCallback {
        handler: Box<dyn InputCallbackHandler>,
    }

    impl InputCallback {
        fn on_audio_ready_f32(&self, input: &[f32], channels: i32) -> bool {
            self.handler
                .on_audio_ready_f32(input, usize::try_from(channels).unwrap_or(0))
        }

        fn on_audio_ready_i16(&self, input: &[i16], channels: i32) -> bool {
            self.handler
                .on_audio_ready_i16(input, usize::try_from(channels).unwrap_or(0))
        }

        fn on_error_after_close(&self, error_code: i32) {
            self.handler.on_error_after_close(error_code);
        }
    }

    pub trait SampleFormat: Copy + Default + Send + Sync + 'static {
        const IS_FLOAT: bool;
    }

    impl SampleFormat for f32 {
        const IS_FLOAT: bool = true;
    }

    impl SampleFormat for i16 {
        const IS_FLOAT: bool = false;
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum HardwareFormat {
        Unspecified,
        I16,
        Float,
        Other,
    }

    pub fn error_disconnected_code() -> i32 {
        ffi::error_disconnected_code()
    }

    // Oboe initializes process-wide AAudioLoader/AAudioExtensions function pointers during open
    // and temporarily toggles process-wide MMAP policy for device quirks. Serialize all opens
    // across playback and capture so full-duplex opens never race.
    static OPEN_LOCK: Mutex<()> = Mutex::new(());

    /// Owned Android Oboe audio stream.
    pub struct Stream {
        inner: UniquePtr<ffi::OboeStream>,
    }

    // SAFETY: `Stream` has exclusive ownership of its `OboeStream` instance and is never shared
    // concurrently across threads (`!Sync`).
    unsafe impl Send for Stream {}

    impl Stream {
        pub fn open<T: SampleFormat>(
            sample_rate: i32,
            prefer_exclusive: bool,
            handler: impl CallbackHandler,
        ) -> Result<Self, String> {
            let callback = Box::new(OutputCallback {
                handler: Box::new(handler),
            });
            let format = if T::IS_FLOAT {
                ffi::SampleFormat::Float
            } else {
                ffi::SampleFormat::I16
            };
            let _opening = OPEN_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let outcome = ffi::open_output_stream(sample_rate, format, prefer_exclusive, callback);
            if !outcome.ok || outcome.stream.is_null() {
                return Err(outcome.error);
            }
            Ok(Self {
                inner: outcome.stream,
            })
        }

        pub fn open_input<T: SampleFormat>(
            sample_rate: i32,
            handler: impl InputCallbackHandler,
        ) -> Result<Self, String> {
            let callback = Box::new(InputCallback {
                handler: Box::new(handler),
            });
            let format = if T::IS_FLOAT {
                ffi::SampleFormat::Float
            } else {
                ffi::SampleFormat::I16
            };
            let _opening = OPEN_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let outcome = ffi::open_input_stream(sample_rate, format, callback);
            if !outcome.ok || outcome.stream.is_null() {
                return Err(outcome.error);
            }
            Ok(Self {
                inner: outcome.stream,
            })
        }

        pub fn start(&mut self) -> Result<(), String> {
            let outcome = self.inner.pin_mut().start();
            if outcome.ok {
                Ok(())
            } else {
                Err(outcome.error)
            }
        }

        pub fn set_performance_hint_enabled(&mut self, enabled: bool) {
            self.inner.pin_mut().set_performance_hint_enabled(enabled);
        }

        pub fn is_performance_hint_enabled(&self) -> bool {
            self.inner.is_performance_hint_enabled()
        }

        pub fn is_exclusive(&self) -> bool {
            self.inner.is_exclusive()
        }

        pub fn is_mmap_used(&mut self) -> bool {
            self.inner.pin_mut().is_mmap_used()
        }

        pub fn get_device_id(&self) -> i32 {
            self.inner.get_device_id()
        }

        pub fn get_hardware_format(&self) -> HardwareFormat {
            match self.inner.get_hardware_format() {
                ffi::HardwareFormat::I16 => HardwareFormat::I16,
                ffi::HardwareFormat::Float => HardwareFormat::Float,
                ffi::HardwareFormat::Other => HardwareFormat::Other,
                _ => HardwareFormat::Unspecified,
            }
        }

        pub fn get_channel_count(&self) -> i32 {
            self.inner.get_channel_count()
        }

        pub fn get_sample_rate(&self) -> i32 {
            self.inner.get_sample_rate()
        }

        pub fn get_device_sample_rate(&self) -> i32 {
            self.inner.get_device_sample_rate()
        }

        pub fn get_frames_per_burst(&mut self) -> i32 {
            self.inner.pin_mut().get_frames_per_burst()
        }

        pub fn get_buffer_size_in_frames(&self) -> i32 {
            self.inner.get_buffer_size_in_frames()
        }

        pub fn get_buffer_capacity_in_frames(&self) -> i32 {
            self.inner.get_buffer_capacity_in_frames()
        }

        pub fn set_buffer_size_in_frames(&mut self, requested_frames: i32) -> Option<i32> {
            let outcome = self
                .inner
                .pin_mut()
                .set_buffer_size_in_frames(requested_frames);
            outcome.ok.then_some(outcome.value)
        }

        pub fn is_xrun_count_supported(&self) -> bool {
            self.inner.is_xrun_count_supported()
        }

        pub fn get_xrun_count(&mut self) -> Option<i32> {
            let outcome = self.inner.pin_mut().get_xrun_count();
            outcome.ok.then_some(outcome.value)
        }

        pub fn calculate_latency_millis(&mut self) -> Option<f64> {
            let outcome = self.inner.pin_mut().calculate_latency_millis();
            outcome.ok.then_some(outcome.value)
        }
    }
}

#[cfg(target_os = "android")]
pub use android::{
    CallbackHandler, HardwareFormat, InputCallbackHandler, SampleFormat, Stream,
    error_disconnected_code,
};
