use super::*;
use std::{thread, time::Duration};

impl Executor {
    pub fn close(&self) -> io::Result<()> {
        let _serial = self.close_serial.lock().expect("hosted lifecycle poisoned");
        let mut first = self.state.control.request_stop().err();
        if let Err(error) = rustix::net::shutdown(&self.control_cancel, rustix::net::Shutdown::Both)
        {
            if !matches!(error, rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) {
                first = Some(error.into());
            } else {
                first.get_or_insert_with(|| error.into());
            }
        }
        let mut threads =
            std::mem::take(&mut *self.threads.lock().expect("native handles poisoned"));
        for native in threads.values_mut() {
            native.start.take();
        }
        let services =
            std::mem::take(&mut *self.services.lock().expect("hosted services poisoned"));
        while threads.values().any(|native| !native.join.is_finished())
            || services.iter().any(|join| !join.is_finished())
        {
            if let Some(error) = &first
                && !matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN))
            {
                // 还有活读者且无法兑现停止，必须让 Sentry 得到真实死亡确认。
                log::error!("cannot stop hosted threads: {error}");
                std::process::abort();
            }
            let result = (|| {
                self.state.message.wake_for_shutdown(&self.state.control)?;
                if let Some(queue) = self.state.queue.get() {
                    queue.wake_for_shutdown(&self.state.control)?;
                }
                self.state.notify()
            })();
            if let Err(error) = result {
                if !matches!(error.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
                    log::error!("cannot wake live hosted threads for shutdown: {error}");
                    std::process::abort();
                }
                first.get_or_insert(error);
            }
            // 仅关闭冷路径：重复原等待点的 wake，封住检查 stop 到 FUTEX_WAIT 的间隙。
            thread::park_timeout(Duration::from_millis(1));
        }
        for native in threads.into_values() {
            match native.join.join() {
                Ok(Ok(())) => (),
                Ok(Err(error)) => {
                    first.get_or_insert(error);
                }
                Err(_) => {
                    first.get_or_insert_with(|| io::Error::other("hosted thread panicked"));
                }
            }
        }
        for service in services {
            match service.join() {
                Ok(Ok(())) => (),
                Ok(Err(error)) => {
                    first.get_or_insert(error);
                }
                Err(_) => {
                    first.get_or_insert_with(|| io::Error::other("hosted service panicked"));
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            log::error!("hosted close failed after joins: {error}");
        }
    }
}
