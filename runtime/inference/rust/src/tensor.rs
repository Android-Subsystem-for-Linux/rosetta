//! Tensor data views, alignment normalization, and ORT value marshaling.

use std::ffi::c_void;

use half::{bf16, f16};
use ort::{
    memory::MemoryInfo,
    session::SessionInputValue,
    value::{Shape, TensorRefMut},
};

use crate::{backend::EngineError, proto::TensorDType};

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

/// Output tensor produced by [`crate::backend::LoadedModel::run`].
#[derive(Clone, Debug)]
pub struct InferOutput {
    pub name: String,
    pub dtype: TensorDType,
    pub shape: Vec<i64>,
    pub bytes: Vec<u8>,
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
            // buffers during `Session::run`.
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

pub(crate) fn extract_output_value(
    name: &str,
    val: &ort::value::DynValue,
) -> Result<InferOutput, EngineError> {
    let ty = val.dtype().tensor_type().ok_or_else(|| {
        EngineError::Runtime(format!("output tensor {name:?} is not a dense tensor"))
    })?;
    let dtype = TensorDType::from_ort(ty).ok_or_else(|| {
        EngineError::Runtime(format!("unsupported output dtype {ty:?} on {name:?}"))
    })?;

    macro_rules! extract_bytes {
        ($rust_ty:ty) => {{
            let (shape, slice) = val
                .try_extract_tensor::<$rust_ty>()
                .map_err(|err| EngineError::Runtime(format!("extract output {name:?}: {err}")))?;
            let shape_vec: Vec<i64> = shape.iter().copied().collect();
            let byte_len = std::mem::size_of_val(slice);
            // SAFETY: `$rust_ty` is a packed primitive / f16 / bf16 / bool value with no padding
            // bytes, and `slice` is valid for `byte_len` contiguous initialized bytes.
            let raw = unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), byte_len) };
            Ok(InferOutput {
                name: name.to_owned(),
                dtype,
                shape: shape_vec,
                bytes: raw.to_vec(),
            })
        }};
    }

    match dtype {
        TensorDType::Bool => extract_bytes!(bool),
        TensorDType::Uint8 => extract_bytes!(u8),
        TensorDType::Uint16 => extract_bytes!(u16),
        TensorDType::Uint32 => extract_bytes!(u32),
        TensorDType::Uint64 => extract_bytes!(u64),
        TensorDType::Int8 => extract_bytes!(i8),
        TensorDType::Int16 => extract_bytes!(i16),
        TensorDType::Int32 => extract_bytes!(i32),
        TensorDType::Int64 => extract_bytes!(i64),
        TensorDType::Fp16 => extract_bytes!(f16),
        TensorDType::Bf16 => extract_bytes!(bf16),
        TensorDType::Fp32 => extract_bytes!(f32),
        TensorDType::Fp64 => extract_bytes!(f64),
    }
}
