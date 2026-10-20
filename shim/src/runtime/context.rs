//! Linux/Android 的 A64 信号现场。复用 libc 布局，按 UAPI 扩展记录找 FPSIMD。

use crate::recovery::NativeState;

pub struct SignalContext<'a> {
    context: &'a mut libc::ucontext_t,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ContextError {
    #[error("无效的 A64 信号扩展记录")]
    Record,
    #[error("A64 信号现场缺少 FPSIMD")]
    Fpsimd,
}

impl<'a> SignalContext<'a> {
    pub(super) fn redirect(&mut self, pc: u64, frame: u64) {
        self.context.uc_mcontext.pc = pc;
        self.context.uc_mcontext.regs[28] = frame;
    }
    pub fn new(context: &'a mut libc::ucontext_t) -> Self {
        Self { context }
    }

    pub fn capture(&self) -> Result<NativeState, ContextError> {
        let context = &self.context.uc_mcontext;
        let mut result = NativeState {
            gpr: context.regs,
            sp: context.sp,
            pc: context.pc,
            flags: context.pstate,
            q: [[0; 16]; 32],
            fpcr: 0,
            fpsr: 0,
        };
        // libc 将 __reserved 表示为私有 Padding。它的起点仍由公开字段和
        // UAPI 的 16 字节对齐确定，不在另一处声明一份 mcontext_t。
        const START: usize =
            (core::mem::offset_of!(libc::mcontext_t, pstate) + 8).next_multiple_of(16);
        const _: () = assert!(core::mem::size_of::<libc::mcontext_t>() >= START + 4096);
        let data = unsafe {
            std::slice::from_raw_parts(
                (context as *const libc::mcontext_t).cast::<u8>().add(START),
                4096,
            )
        };
        let mut offset = 0usize;
        while let Some(header) = data.get(offset..offset + 8) {
            let magic = u32::from_ne_bytes(header[..4].try_into().expect("header"));
            let size = u32::from_ne_bytes(header[4..].try_into().expect("header")) as usize;
            if magic == 0 && size == 0 {
                break;
            }
            if size < 16 || !size.is_multiple_of(16) || size > data.len() - offset {
                return Err(ContextError::Record);
            }
            if magic == 0x4650_8001 {
                if size != 528 {
                    return Err(ContextError::Record);
                }
                let record = &data[offset..offset + size];
                result.fpsr =
                    u64::from(u32::from_ne_bytes(record[8..12].try_into().expect("FPSR")));
                result.fpcr =
                    u64::from(u32::from_ne_bytes(record[12..16].try_into().expect("FPCR")));
                for (index, q) in result.q.iter_mut().enumerate() {
                    q.copy_from_slice(&record[16 + index * 16..32 + index * 16]);
                }
                return Ok(result);
            }
            offset += size;
        }
        Err(ContextError::Fpsimd)
    }
}
