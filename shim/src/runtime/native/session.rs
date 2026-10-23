use super::NativeCache;

/// 执行会话是一次从 Rust 进入原生代码到返回 Rust 的区间。A64 guest 能使
/// 已核对来源失效的同 AS 事件（IC、ISB、syscall、映射编辑、暂停）都先返回
/// Rust，所以会话内同一入口只需完整比较一次；下一次入场的新会话重新核对，
/// 两次激活之间的外部写入和 EOF 仍会被看到。
///
/// 戳表按 NativeCache 的槽号索引，每项是 `[入口头地址, 会话号]`，表示本线程
/// 在该会话中已核对该入口的全部来源，并已对其机器码发布执行过 ISB。只由所属
/// 执行线程的分派器读写，不跨线程共享，也不需要清零：会话号单调递增，旧戳
/// 永不匹配。
pub(in crate::runtime) struct NativeSession {
    session: u64,
    stamps: Box<[[u64; 2]; NativeCache::SLOT_COUNT]>,
}

impl Default for NativeSession {
    fn default() -> Self {
        Self {
            session: 0,
            stamps: Box::new([[0; 2]; NativeCache::SLOT_COUNT]),
        }
    }
}

impl NativeSession {
    /// 开始新会话，返回本次 NativeControl 使用的戳表与会话号。每次原生调用
    /// 加一，u64 在进程期内不会回绕；会话号 0 只属于初始空戳。
    pub(in crate::runtime) fn begin(&mut self) -> (*mut [u64; 2], u64) {
        self.session += 1;
        (self.stamps.as_mut_ptr(), self.session)
    }
}
