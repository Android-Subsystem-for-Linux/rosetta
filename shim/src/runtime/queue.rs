//! 原 Go contextQueue 的原子消费端；共享布局由 Go 生成，调度状态归 Rust。
mod context;
mod receive;
mod spinning;
mod thread;
mod wait;

use super::{RunControl, abi::*, files::FileResource, memory::AddressSpace, shared};
use crate::{source::Isa, state::Frame};
pub use context::Context;
use spinning::Spinners;
use std::{
    io,
    marker::PhantomData,
    ptr::NonNull,
    rc::Rc,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

const STRIDE: usize = SYSMSG__ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT;
const CONTEXTS: u32 = SYSTRAP_MAX_CONTEXT_QUEUE_ENTRIES;

/// 只借用唯一地址空间的协议区；不建立第二个映射所有者或队列镜像。
pub struct Queue {
    queue: NonNull<u8>,
    contexts: NonNull<u8>,
    logical_queue: u64,
    logical_contexts: u64,
    spinners: Spinners,
    deep_sleep: u64,
}

// 原子协议字跨线程共享；payload 只在唯一 Context token 下访问。
// 构造者须保证所有视图读者退出之前，映射、权限和文件长度保持有效。
unsafe impl Send for Queue {}
unsafe impl Sync for Queue {}

/// 绑定当前原生线程的一个 Msg 和它实际承担的 active 计数义务。
/// Context 借用 &mut Thread，不能两个执行者同时使用同一个消息。
pub struct Thread<'q> {
    queue: &'q Queue,
    message: NonNull<u8>,
    id: u32,
    active: bool,
    collect_epoch: u64,
    /// 当前 Context 的执行现场。每次认领都从 Context 载入架构状态；它留在线程里，
    /// 不随 Context 令牌在调用之间整块搬运。
    frame: Frame,
    _native_thread: PhantomData<Rc<()>>,
}

impl Queue {
    /// 队列与 context 区必须是指定 memory file 的连续共享 RW 来源。
    /// context 区完整包含全部上游 slot，不能只映射当前测试用到的几个。
    /// 校验成功后固定覆盖页至 AS 退役；不延长 AS 或 backing 的生命期。
    ///
    /// # Safety
    /// 所有 Queue/Thread/Context 及关闭调用结束前，调用者保持唯一 AS、映射、
    /// 权限和 backing 长度稳定；Sentry 独占 producer，每个 CID 最多一次
    /// 在队/执行；所有消费者只经本队列认领。deep_sleep 使用 CNTVCT tick。
    pub unsafe fn new(
        space: &mut AddressSpace,
        queue_address: u64,
        context_address: u64,
        memory: &FileResource,
        deep_sleep: u64,
    ) -> io::Result<Self> {
        const _: () = {
            assert!(THREAD_CONTEXT_SIZE <= STRIDE);
            assert!(CONTEXT_QUEUE_RINGBUFFER_ARRAY_LEN == CONTEXTS as usize);
            assert!(CONTEXT_QUEUE_RINGBUFFER_ELEMENT_SIZE == size_of::<AtomicU64>());
            assert!(CONTEXTS.is_power_of_two());
        };
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        if !queue_address.is_multiple_of(64)
            || !context_address.is_multiple_of(STRIDE as u64)
            || deep_sleep == 0
        {
            return Err(invalid());
        }
        let context_end = context_address
            .checked_add(STRIDE as u64 * u64::from(CONTEXTS))
            .ok_or_else(invalid)?;
        let queue_end = queue_address
            .checked_add(CONTEXT_QUEUE_SIZE as u64)
            .ok_or_else(invalid)?;
        if queue_address < context_end && context_address < queue_end {
            return Err(invalid());
        }
        let permissions = libc::PROT_READ | libc::PROT_WRITE;
        let view = Self {
            queue: shared::mapping(space, queue_address..queue_end, memory, None, permissions)?,
            contexts: shared::mapping(
                space,
                context_address..context_end,
                memory,
                None,
                permissions,
            )?,
            logical_contexts: context_address,
            logical_queue: queue_address,
            spinners: Spinners::new(),
            deep_sleep,
        };
        let (_, queue_source) = shared::source_range(space, queue_address..queue_end)?;
        let (_, context_source) = shared::source_range(space, context_address..context_end)?;
        if queue_source.start < context_source.end && context_source.start < queue_source.end {
            return Err(invalid());
        }
        space.pin_protocol(&[
            shared::pages(queue_address..queue_end)?,
            shared::pages(context_address..context_end)?,
        ])?;
        Ok(view)
    }

    pub(super) fn word(&self, offset: usize) -> &AtomicU32 {
        unsafe { &*self.queue.as_ptr().add(offset).cast() }
    }

    /// 设置本地停止请求并唤醒等待队列的执行线程。仅 worker 等待这个 key；
    /// Sentry 的 reply/state 等待不在这里，唤醒不会伪造 Context 完成。
    /// 控制者重复调用直至所有线程真实退出并 join，再释放协议区。
    pub fn wake_for_shutdown(&self, control: &RunControl) -> io::Result<()> {
        control.request_stop()?;
        let result = unsafe {
            libc::syscall(
                libc::SYS_futex,
                self.word(CONTEXT_QUEUE_NUM_THREADS_TO_WAKEUP_OFFSET)
                    .as_ptr(),
                libc::FUTEX_WAKE,
                i32::MAX as u32,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

pub(super) fn ticks() -> u64 {
    let ticks: u64;
    // 与 Go cputicks 相同。保留编译器 memory clobber，不能将读 clock
    // 提到取得 payload 所有权以前，或移过完成发布。
    unsafe {
        core::arch::asm!("isb", "mrs {ticks}, cntvct_el0", ticks = out(reg) ticks, options(nostack, preserves_flags))
    };
    ticks
}
