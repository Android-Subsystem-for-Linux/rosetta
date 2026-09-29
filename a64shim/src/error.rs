//! crate 级错误类型：生产模块内部失败统一收敛于此。
//!
//! Display 一律保持原有中文原因串；跨越 uniffi/C ABI 边界时由 lib.rs
//! 转换。回给客体的系统调用 errno 仍是数值，不经本类型。

/// 生产模块的统一错误。
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// 宿主系统调用失败；errno 为内核返回值取负后的绝对值。
    #[error("{reason}")]
    Io { reason: &'static str, errno: i32 },
    /// 共享映射或客体地址窗失败。
    #[error("{0}")]
    Mapping(&'static str),
    /// systrap 队列/协议违背。
    #[error("{0}")]
    Queue(&'static str),
    /// FD 有序通道(courier)建立失败。
    #[error("{0}")]
    Courier(&'static str),
    /// Gum/Stalker 装配失败。
    #[error("{0}")]
    Stalker(&'static str),
    /// 信号与客体上下文恢复失败。
    #[error("{0}")]
    Signal(&'static str),
    /// 暂无条件归类的静态原因。
    #[error("{0}")]
    Reason(&'static str),
}

impl Error {
    /// 内核 errno(Io 变体);其余变体无 errno。
    pub fn errno(&self) -> Option<i32> {
        match self {
            Self::Io { errno, .. } => Some(*errno),
            _ => None,
        }
    }
}
