//! `cxx.rs` bridge over upstream Google Oboe 1.11.2 (`liboboe.so`).

use crate::ring;
use cxx::UniquePtr;

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "is_performance_hint_enabled is called only by audio_oboe_device_test"
    )
)]
mod bridge {
    use super::OutputCallback;

    #[cxx::bridge(namespace = "rosetta::audio::oboe")]
    pub(super) mod ffi {
        #[repr(u8)]
        enum SampleFormat {
            Float = 0,
            I16 = 1,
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

            fn on_audio_ready_f32(&self, output: &mut [f32]) -> bool;
            fn on_audio_ready_i16(&self, output: &mut [i16]) -> bool;
            fn on_error_after_close(&self, error_code: i32);
        }

        unsafe extern "C++" {
            include!("bridge.hpp");

            type OboeStream;

            fn error_disconnected_code() -> i32;
            fn open_output_stream(
                sample_rate: i32,
                format: SampleFormat,
                callback: Box<OutputCallback>,
            ) -> OpenOutcome;

            fn start(self: Pin<&mut OboeStream>) -> StatusOutcome;
            fn set_performance_hint_enabled(self: Pin<&mut OboeStream>, enabled: bool);
            fn is_performance_hint_enabled(self: &OboeStream) -> bool;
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

pub(crate) trait CallbackHandler: Send + Sync + 'static {
    fn on_audio_ready_f32(&self, _output: &mut [[f32; 2]]) -> bool {
        false
    }

    fn on_audio_ready_i16(&self, _output: &mut [[i16; 2]]) -> bool {
        false
    }

    fn on_error_after_close(&self, error_code: i32);
}

struct OutputCallback {
    handler: Box<dyn CallbackHandler>,
}

impl OutputCallback {
    fn on_audio_ready_f32(&self, output: &mut [f32]) -> bool {
        self.handler
            .on_audio_ready_f32(output.as_chunks_mut::<2>().0)
    }

    fn on_audio_ready_i16(&self, output: &mut [i16]) -> bool {
        self.handler
            .on_audio_ready_i16(output.as_chunks_mut::<2>().0)
    }

    fn on_error_after_close(&self, error_code: i32) {
        self.handler.on_error_after_close(error_code);
    }
}

pub(crate) trait SampleFormat: ring::Sample {
    const FFI_FORMAT: ffi::SampleFormat;
}

impl SampleFormat for f32 {
    const FFI_FORMAT: ffi::SampleFormat = ffi::SampleFormat::Float;
}

impl SampleFormat for i16 {
    const FFI_FORMAT: ffi::SampleFormat = ffi::SampleFormat::I16;
}

pub(crate) fn error_disconnected_code() -> i32 {
    ffi::error_disconnected_code()
}

/// Owned Android Oboe stereo output stream.
pub(crate) struct Stream {
    inner: UniquePtr<ffi::OboeStream>,
}

// SAFETY: `Stream` has exclusive ownership of its `OboeStream` instance and is never shared
// concurrently across threads (`!Sync`).
unsafe impl Send for Stream {}

impl Stream {
    pub(crate) fn open<T: SampleFormat>(
        sample_rate: i32,
        handler: impl CallbackHandler,
    ) -> Result<Self, String> {
        let callback = Box::new(OutputCallback {
            handler: Box::new(handler),
        });
        let outcome = ffi::open_output_stream(sample_rate, T::FFI_FORMAT, callback);
        if !outcome.ok || outcome.stream.is_null() {
            return Err(outcome.error);
        }
        Ok(Self {
            inner: outcome.stream,
        })
    }

    pub(crate) fn start(&mut self) -> Result<(), String> {
        let outcome = self.inner.pin_mut().start();
        if outcome.ok {
            Ok(())
        } else {
            Err(outcome.error)
        }
    }

    pub(crate) fn set_performance_hint_enabled(&mut self, enabled: bool) {
        self.inner.pin_mut().set_performance_hint_enabled(enabled);
    }

    #[cfg(test)]
    pub(crate) fn is_performance_hint_enabled(&self) -> bool {
        self.inner.is_performance_hint_enabled()
    }

    pub(crate) fn get_sample_rate(&self) -> i32 {
        self.inner.get_sample_rate()
    }

    pub(crate) fn get_device_sample_rate(&self) -> i32 {
        self.inner.get_device_sample_rate()
    }

    pub(crate) fn get_frames_per_burst(&mut self) -> i32 {
        self.inner.pin_mut().get_frames_per_burst()
    }

    pub(crate) fn get_buffer_size_in_frames(&self) -> i32 {
        self.inner.get_buffer_size_in_frames()
    }

    pub(crate) fn get_buffer_capacity_in_frames(&self) -> i32 {
        self.inner.get_buffer_capacity_in_frames()
    }

    pub(crate) fn set_buffer_size_in_frames(&mut self, requested_frames: i32) -> Option<i32> {
        let outcome = self
            .inner
            .pin_mut()
            .set_buffer_size_in_frames(requested_frames);
        outcome.ok.then_some(outcome.value)
    }

    pub(crate) fn is_xrun_count_supported(&self) -> bool {
        self.inner.is_xrun_count_supported()
    }

    pub(crate) fn get_xrun_count(&mut self) -> Option<i32> {
        let outcome = self.inner.pin_mut().get_xrun_count();
        outcome.ok.then_some(outcome.value)
    }

    pub(crate) fn calculate_latency_millis(&mut self) -> Option<f64> {
        let outcome = self.inner.pin_mut().calculate_latency_millis();
        outcome.ok.then_some(outcome.value)
    }
}
