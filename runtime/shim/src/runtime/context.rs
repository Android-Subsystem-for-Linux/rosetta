//! Linux/Android 的 A64 信号现场；复用 libc 布局，扩展记录只读 reserved。

mod records;

use crate::recovery::NativeState;

// libc 将 __reserved 表示为私有 Padding；起点由公开字段与 UAPI 对齐确定，
// 不在另一处重定义 mcontext_t，也不沿 extra_context 指针读取别处内存。
const RECORDS_OFFSET: usize =
    (core::mem::offset_of!(libc::mcontext_t, pstate) + 8).next_multiple_of(16);
const RECORDS_BYTES: usize = 4096;
const _: () = assert!(core::mem::size_of::<libc::mcontext_t>() >= RECORDS_OFFSET + RECORDS_BYTES);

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
    pub(super) fn set_return(&mut self, value: u64) {
        self.context.uc_mcontext.regs[0] = value;
    }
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
            syndrome: None,
        };
        let data = unsafe {
            std::slice::from_raw_parts(
                (context as *const libc::mcontext_t)
                    .cast::<u8>()
                    .add(RECORDS_OFFSET),
                RECORDS_BYTES,
            )
        };
        Self::capture_records(data, &mut result)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
