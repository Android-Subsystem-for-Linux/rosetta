use std::io;

/// 固定映射失败所处的实际阶段；错误码本身不能证明映射仍归调用方所有。
#[derive(Debug, thiserror::Error)]
pub enum FixedError {
    /// 原生 MAP_FIXED 尚未调用；预检失败不改变原映射。
    #[error("fixed mapping rejected before update: {0}")]
    BeforeUpdate(#[source] io::Error),
    /// 原生 MAP_FIXED 已调用并失败；旧映射或地址所有权可能已经丢失。
    #[error("native fixed mapping update failed: {0}")]
    NativeUpdate(#[source] io::Error),
}

impl FixedError {
    pub fn error(&self) -> &io::Error {
        match self {
            Self::BeforeUpdate(error) | Self::NativeUpdate(error) => error,
        }
    }

    /// 返回原始错误，而非重新包装；保留 raw_os_error、kind 与内部 source。
    pub fn into_io_error(self) -> io::Error {
        match self {
            Self::BeforeUpdate(error) | Self::NativeUpdate(error) => error,
        }
    }
}

impl From<FixedError> for io::Error {
    fn from(error: FixedError) -> Self {
        error.into_io_error()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn both_stages_keep_native_errno_through_source_and_io_conversion() {
        for wrap in [FixedError::BeforeUpdate, FixedError::NativeUpdate] {
            for errno in [libc::EINVAL, libc::EACCES, libc::ENOMEM] {
                let error = wrap(io::Error::from_raw_os_error(errno));
                assert_eq!(error.error().raw_os_error(), Some(errno));
                let source = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
                assert_eq!(source.raw_os_error(), Some(errno));
                assert!(error.to_string().contains(&source.to_string()));
                let original: io::Error = error.into();
                assert_eq!(original.raw_os_error(), Some(errno));
            }
        }
    }

    #[test]
    fn extracting_io_error_keeps_a_non_os_source_without_rewrapping() {
        #[derive(Debug, thiserror::Error)]
        #[error("original mapping diagnostic")]
        struct Diagnostic;

        for wrap in [FixedError::BeforeUpdate, FixedError::NativeUpdate] {
            let error = wrap(io::Error::new(io::ErrorKind::Unsupported, Diagnostic));
            let original = error.into_io_error();
            assert_eq!(original.kind(), io::ErrorKind::Unsupported);
            assert!(original.get_ref().unwrap().is::<Diagnostic>());
        }
    }
}
