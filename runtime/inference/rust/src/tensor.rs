//! Tensor data views, alignment normalization, and ORT value marshaling.

use std::ffi::c_void;

use half::{bf16, f16};
use ort::{
    memory::MemoryInfo,
    session::SessionInputValue,
    value::{DynTensorValueType, DynValue, DynValueRefMut, Shape, TensorRefMut, ValueType},
};

use crate::{
    backend::EngineError,
    proto::{TensorDType, checked_tensor_byte_size},
    shm::ShmRegion,
};

/// Backing byte buffer for one inference input tensor.
pub enum InputData<'a> {
    /// Private request-owned bytes from `raw_input_contents`.
    Raw(&'a [u8]),
    /// Pointer into a shrink-sealed `MmapRaw` shared memory region kept alive by `Arc<ShmRegion>`.
    /// Never turned into `&[u8]` to avoid aliasing UB against concurrent guest or output writes.
    Shm { ptr: *const u8, len: usize },
}

impl InputData<'_> {
    pub fn len(&self) -> usize {
        match self {
            Self::Raw(slice) => slice.len(),
            Self::Shm { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Input tensor view passed into [`crate::backend::LoadedModel::run`].
pub struct InferInput<'a> {
    pub name: &'a str,
    pub dtype: TensorDType,
    pub shape: &'a [i64],
    pub data: InputData<'a>,
}

/// Destination for one requested inference output tensor.
pub enum OutputTarget<'a> {
    /// Collect output tensor bytes into `OutputData::Raw` for `raw_output_contents`.
    Raw,
    /// Write output directly into a validated disjoint span of a shrink-sealed `MmapRaw`
    /// shared memory region kept alive by `Arc<ShmRegion>` across `run`.
    Shm {
        region: &'a ShmRegion,
        offset: u64,
        byte_size: usize,
    },
}

/// Requested output tensor passed into [`crate::backend::LoadedModel::run`].
pub struct InferOutputRequest<'a> {
    pub name: &'a str,
    pub target: OutputTarget<'a>,
}

/// Output tensor storage produced by [`crate::backend::LoadedModel::run`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputData {
    /// Owned bytes to return in `ModelInferResponse.raw_output_contents`.
    Raw(Vec<u8>),
    /// Output bytes were written directly into the requested `/dev/shm` span (either zero-copy
    /// via `IoBinding::bind_output` or single-copy direct write on dynamic/unaligned fallback).
    ShmWritten { byte_len: usize },
}

/// Output tensor produced by [`crate::backend::LoadedModel::run`].
#[derive(Clone, Debug)]
pub struct InferOutput {
    pub name: String,
    pub dtype: TensorDType,
    pub shape: Vec<i64>,
    pub data: OutputData,
}

/// Zero-copy pointer view when input bytes meet element alignment and cannot violate Rust
/// invariants via concurrent guest mutation; otherwise holds an 8-byte aligned private copy.
pub(crate) enum AlignedBytes {
    BorrowedPtr(*const u8),
    Owned(Vec<u64>),
}

impl AlignedBytes {
    pub(crate) fn for_input(dtype: TensorDType, data: &InputData<'_>) -> Result<Self, EngineError> {
        match *data {
            InputData::Raw(bytes) => {
                if dtype == TensorDType::Bool && bytes.iter().any(|&b| b > 1) {
                    return Err(EngineError::InvalidArgument(
                        "BOOL tensor bytes must be 0 or 1".to_owned(),
                    ));
                }
                if (bytes.as_ptr() as usize).is_multiple_of(dtype.elem_align()) {
                    return Ok(Self::BorrowedPtr(bytes.as_ptr()));
                }
                Ok(Self::Owned(copy_aligned_raw(bytes.as_ptr(), bytes.len())))
            }
            InputData::Shm { ptr, len } => {
                // Copy BOOL inputs out of guest-writable MAP_SHARED memory before validating so a
                // concurrent guest write cannot mutate a byte to > 1 after validation.
                if dtype == TensorDType::Bool {
                    let storage = copy_aligned_raw(ptr, len);
                    // SAFETY: `storage` is a private initialized `Vec<u64>` of at least `len` bytes.
                    let copied =
                        unsafe { std::slice::from_raw_parts(storage.as_ptr().cast::<u8>(), len) };
                    if copied.iter().any(|&b| b > 1) {
                        return Err(EngineError::InvalidArgument(
                            "BOOL tensor bytes must be 0 or 1".to_owned(),
                        ));
                    }
                    return Ok(Self::Owned(storage));
                }
                if (ptr as usize).is_multiple_of(dtype.elem_align()) {
                    return Ok(Self::BorrowedPtr(ptr));
                }
                Ok(Self::Owned(copy_aligned_raw(ptr, len)))
            }
        }
    }

    pub(crate) fn as_ptr(&self) -> *const u8 {
        match self {
            Self::BorrowedPtr(ptr) => *ptr,
            Self::Owned(buf) => buf.as_ptr().cast::<u8>(),
        }
    }
}

fn copy_aligned_raw(src: *const u8, len: usize) -> Vec<u64> {
    let words = len.div_ceil(std::mem::size_of::<u64>());
    let mut storage = vec![0u64; words];
    if len > 0 {
        // SAFETY: `src` is valid for `len` readable bytes (either a private slice or an in-bounds
        // range of a shrink-sealed `MmapRaw` kept alive by the caller), and `storage` holds
        // `words * 8 >= len` initialized writable bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(src, storage.as_mut_ptr().cast::<u8>(), len);
        }
    }
    storage
}

pub(crate) fn build_input_value<'a>(
    dtype: TensorDType,
    shape: &[i64],
    aligned: &'a AlignedBytes,
) -> Result<SessionInputValue<'a>, EngineError> {
    let ort_shape = Shape::from(shape);
    let mem_info = MemoryInfo::default();
    let ptr = aligned.as_ptr().cast_mut().cast::<c_void>();

    macro_rules! make_tensor {
        ($ty:ty) => {{
            // SAFETY: `aligned` (and any underlying `Arc<ShmRegion>`) lives for `'a`, its byte
            // length matches `shape * size_of::<$ty>()` (validated before calling `run`), its
            // pointer is aligned to `align_of::<$ty>()`, and ONNX Runtime only reads input tensor
            // buffers during `Session::run` / `Session::run_binding`.
            let tensor = unsafe { TensorRefMut::<$ty>::from_raw(mem_info, ptr, ort_shape) }
                .map_err(|err| EngineError::Runtime(format!("create input tensor: {err}")))?;
            Ok(SessionInputValue::from(tensor))
        }};
    }

    match dtype {
        TensorDType::Bool => make_tensor!(bool),
        TensorDType::Uint8 => make_tensor!(u8),
        TensorDType::Uint16 => make_tensor!(u16),
        TensorDType::Uint32 => make_tensor!(u32),
        TensorDType::Uint64 => make_tensor!(u64),
        TensorDType::Int8 => make_tensor!(i8),
        TensorDType::Int16 => make_tensor!(i16),
        TensorDType::Int32 => make_tensor!(i32),
        TensorDType::Int64 => make_tensor!(i64),
        TensorDType::Fp16 => make_tensor!(f16),
        TensorDType::Bf16 => make_tensor!(bf16),
        TensorDType::Fp32 => make_tensor!(f32),
        TensorDType::Fp64 => make_tensor!(f64),
    }
}

/// Wraps a caller-owned, element-aligned, disjoint writable buffer as an ORT `DynValueRefMut`
/// suitable for [`ort::session::IoBinding::bind_output`].
///
/// # Safety
/// - `ptr` must be valid for writes of `checked_tensor_byte_size(dtype, shape)` bytes and aligned
///   to `dtype.elem_align()`.
/// - The underlying backing mapping (e.g., shrink-sealed `MmapRaw` kept alive by `Arc<ShmRegion>`)
///   must outlive both the returned value and any `IoBinding` it is bound into.
/// - No other input or output in the same inference run may overlap this memory range.
pub(crate) unsafe fn build_output_value<'a>(
    dtype: TensorDType,
    shape: &[i64],
    ptr: *mut u8,
) -> Result<DynValueRefMut<'a>, EngineError> {
    let ort_shape = Shape::from(shape);
    let mem_info = MemoryInfo::default();
    let raw_ptr = ptr.cast::<c_void>();

    macro_rules! make_tensor {
        ($ty:ty) => {{
            // SAFETY: Preconditions documented above are upheld by the caller.
            let tensor = unsafe { TensorRefMut::<$ty>::from_raw(mem_info, raw_ptr, ort_shape) }
                .map_err(|err| EngineError::Runtime(format!("create output tensor: {err}")))?;
            Ok(tensor.into_dyn())
        }};
    }

    match dtype {
        TensorDType::Bool => make_tensor!(bool),
        TensorDType::Uint8 => make_tensor!(u8),
        TensorDType::Uint16 => make_tensor!(u16),
        TensorDType::Uint32 => make_tensor!(u32),
        TensorDType::Uint64 => make_tensor!(u64),
        TensorDType::Int8 => make_tensor!(i8),
        TensorDType::Int16 => make_tensor!(i16),
        TensorDType::Int32 => make_tensor!(i32),
        TensorDType::Int64 => make_tensor!(i64),
        TensorDType::Fp16 => make_tensor!(f16),
        TensorDType::Bf16 => make_tensor!(bf16),
        TensorDType::Fp32 => make_tensor!(f32),
        TensorDType::Fp64 => make_tensor!(f64),
    }
}

/// Inspects an output tensor's `(dtype, shape, byte_len)` purely from ORT metadata without
/// dereferencing or forming Rust references over its data buffer.
pub(crate) fn extract_output_tensor_meta(
    name: &str,
    val: &DynValue,
) -> Result<(TensorDType, Vec<i64>, usize), EngineError> {
    match val.dtype() {
        ValueType::Tensor { ty, shape, .. } => {
            let dtype = TensorDType::from_ort(*ty).ok_or_else(|| {
                EngineError::Runtime(format!("unsupported output dtype {ty:?} on {name:?}"))
            })?;
            let shape_vec: Vec<i64> = shape.iter().copied().collect();
            let byte_len = checked_tensor_byte_size(dtype, &shape_vec).map_err(|err| {
                EngineError::Runtime(format!("invalid output shape on {name:?}: {err}"))
            })?;
            Ok((dtype, shape_vec, byte_len))
        }
        _ => Err(EngineError::Runtime(format!(
            "output tensor {name:?} is not a dense tensor"
        ))),
    }
}

/// Returns the raw data pointer backing an ORT output tensor without constructing a Rust slice.
pub(crate) fn output_tensor_data_ptr(name: &str, val: &DynValue) -> Result<*const u8, EngineError> {
    let tensor_ref = val
        .view()
        .downcast::<DynTensorValueType>()
        .map_err(|err| EngineError::Runtime(format!("output tensor {name:?} downcast: {err}")))?;
    Ok(tensor_ref.data_ptr().cast::<u8>())
}

fn with_output_raw_bytes<R>(
    name: &str,
    val: &DynValue,
    f: impl FnOnce(TensorDType, Vec<i64>, &[u8]) -> Result<R, EngineError>,
) -> Result<R, EngineError> {
    let ty = val.dtype().tensor_type().ok_or_else(|| {
        EngineError::Runtime(format!("output tensor {name:?} is not a dense tensor"))
    })?;
    let dtype = TensorDType::from_ort(ty).ok_or_else(|| {
        EngineError::Runtime(format!("unsupported output dtype {ty:?} on {name:?}"))
    })?;

    macro_rules! visit_bytes {
        ($rust_ty:ty) => {{
            let (shape, slice) = val
                .try_extract_tensor::<$rust_ty>()
                .map_err(|err| EngineError::Runtime(format!("extract output {name:?}: {err}")))?;
            let shape_vec: Vec<i64> = shape.iter().copied().collect();
            let byte_len = std::mem::size_of_val(slice);
            // SAFETY: `$rust_ty` is a packed primitive / f16 / bf16 / bool value with no padding
            // bytes, and `slice` is valid for `byte_len` contiguous initialized bytes in ORT's
            // private host-CPU output buffer.
            let raw = unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), byte_len) };
            f(dtype, shape_vec, raw)
        }};
    }

    match dtype {
        TensorDType::Bool => visit_bytes!(bool),
        TensorDType::Uint8 => visit_bytes!(u8),
        TensorDType::Uint16 => visit_bytes!(u16),
        TensorDType::Uint32 => visit_bytes!(u32),
        TensorDType::Uint64 => visit_bytes!(u64),
        TensorDType::Int8 => visit_bytes!(i8),
        TensorDType::Int16 => visit_bytes!(i16),
        TensorDType::Int32 => visit_bytes!(i32),
        TensorDType::Int64 => visit_bytes!(i64),
        TensorDType::Fp16 => visit_bytes!(f16),
        TensorDType::Bf16 => visit_bytes!(bf16),
        TensorDType::Fp32 => visit_bytes!(f32),
        TensorDType::Fp64 => visit_bytes!(f64),
    }
}

pub(crate) fn extract_output_value(name: &str, val: &DynValue) -> Result<InferOutput, EngineError> {
    with_output_raw_bytes(name, val, |dtype, shape, raw| {
        Ok(InferOutput {
            name: name.to_owned(),
            dtype,
            shape,
            data: OutputData::Raw(raw.to_vec()),
        })
    })
}

/// Copies an ORT-allocated CPU output tensor directly into a validated disjoint `/dev/shm` span
/// in a single copy without allocating an intermediate `Vec<u8>`.
///
/// # Safety
/// Caller must guarantee that `[offset, offset + byte_size)` in `region` does not overlap any
/// other input or output span on the same backing shm object, and that `val` is backed by ORT's
/// private CPU buffer (not aliasing `region`).
pub(crate) unsafe fn write_output_value_to_shm(
    name: &str,
    val: &DynValue,
    region: &ShmRegion,
    offset: u64,
    byte_size: usize,
) -> Result<InferOutput, EngineError> {
    with_output_raw_bytes(name, val, |dtype, shape, raw| {
        if raw.len() > byte_size {
            return Err(EngineError::InvalidArgument(format!(
                "output {name:?} produced {} bytes exceeding shared_memory_byte_size {byte_size}",
                raw.len()
            )));
        }
        // SAFETY: Caller verified non-overlapping shm span and `raw` resides in ORT's private
        // CPU output allocation.
        unsafe { region.write_disjoint(offset, raw) }
            .map_err(|err| EngineError::InvalidArgument(err.to_string()))?;
        Ok(InferOutput {
            name: name.to_owned(),
            dtype,
            shape,
            data: OutputData::ShmWritten {
                byte_len: raw.len(),
            },
        })
    })
}
