use super::*;
use std::sync::{MutexGuard, RwLockWriteGuard};

/// 唯一映射编辑者；暂停期间等待全部执行许可归还。
pub struct Suspension<'a> {
    control: &'a RunControl,
    guards: Option<(RwLockWriteGuard<'a, ()>, MutexGuard<'a, ()>)>,
}

impl RunControl {
    /// 先发布 PAUSE，再通知实际执行线程退场，最后等待它们归还许可。
    /// notify 只负责通知，不在其中申请执行许可或嵌套映射编辑。
    pub fn suspend(&self, notify: impl FnOnce() -> io::Result<()>) -> io::Result<Suspension<'_>> {
        self.suspend_if(|| true, notify)
            .map(|pause| pause.expect("unconditional suspend always pauses"))
    }

    /// 取得 edit 锁后先核对条件；返回 false 时直接释放 edit，不发布 PAUSE、
    /// 不通知、不等待执行许可。
    pub fn suspend_if(
        &self,
        should_suspend: impl FnOnce() -> bool,
        notify: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Option<Suspension<'_>>> {
        let edit = self
            .edit
            .lock()
            .map_err(|_| io::Error::other("mapping edit lock is poisoned"))?;
        if !should_suspend() {
            return Ok(None);
        }
        self.command.fetch_or(PAUSE, Ordering::Release);
        let result = (|| {
            notify()?;
            self.execution
                .write()
                .map_err(|_| io::Error::other("execution permit lock is poisoned"))
        })();
        match result {
            Ok(execution) => Ok(Some(Suspension {
                control: self,
                guards: Some((execution, edit)),
            })),
            Err(error) => {
                if let Err(resume) = self.clear_pause() {
                    log::error!("failed to resume after pause error {error}: {resume}");
                }
                Err(error)
            }
        }
    }
}

impl Suspension<'_> {
    pub fn resume(mut self) -> io::Result<()> {
        self.release()
    }

    fn release(&mut self) -> io::Result<()> {
        let Some((execution, edit)) = self.guards.take() else {
            return Ok(());
        };
        drop(execution);
        let result = self.control.clear_pause();
        drop(edit);
        result
    }
}

impl Drop for Suspension<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            log::error!("failed to resume execution after mapping edit: {error}");
        }
    }
}
