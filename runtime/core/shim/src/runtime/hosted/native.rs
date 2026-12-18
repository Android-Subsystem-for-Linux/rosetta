mod mask;

use super::*;
use crate::runtime::{ExecutionThread, filter, protocol};
use std::{os::fd::OwnedFd, sync::mpsc, thread};

impl Executor {
    pub(super) fn create(&self, id: u32, interrupt: OwnedFd) -> io::Result<i32> {
        let _serial = self.close_serial.lock().expect("hosted lifecycle poisoned");
        self.state
            .config
            .validate_thread_id(id)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        if self.state.control.is_stopping() {
            return Err(io::Error::from_raw_os_error(libc::ECANCELED));
        }
        if self
            .threads
            .lock()
            .expect("native handles poisoned")
            .contains_key(&id)
        {
            return Err(io::Error::from_raw_os_error(libc::EEXIST));
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let service = Arc::clone(&self.state);
        let mask = mask::BirthMask::block()?;
        let join = thread::Builder::new()
            .name(format!("a64-exec-{id}"))
            .spawn(move || {
                if let Ok(result) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    service.native(id, interrupt, &sender)
                })) {
                    result
                } else {
                    log::error!("hosted native thread panicked: id={id}");
                    std::process::abort()
                }
            });
        drop(mask);
        let join = join?;
        match receiver.recv() {
            Ok(Ok((tid, wake, applied_nice))) => {
                let mut threads = self.threads.lock().expect("native handles poisoned");
                threads.insert(
                    id,
                    NativeThread {
                        tid,
                        join,
                        _wake: wake,
                    },
                );
                let latest_nice = self.state.current_nice.load(Ordering::Acquire);
                if latest_nice != applied_nice {
                    apply_thread_nice(id, tid, latest_nice);
                }
                Ok(tid)
            }
            result => {
                let error = match result {
                    Ok(Err(error)) => error,
                    Err(_) => io::Error::from_raw_os_error(libc::ECANCELED),
                    Ok(Ok(_)) => unreachable!(),
                };
                let joined = join
                    .join()
                    .map_err(|_| io::Error::other("native bootstrap panicked"))?;
                joined?;
                Err(error)
            }
        }
    }
}

impl State {
    fn native(
        self: &Arc<Self>,
        id: u32,
        interrupt: OwnedFd,
        ready: &mpsc::SyncSender<io::Result<(i32, Arc<Wake>, i32)>>,
    ) -> io::Result<()> {
        let execution = (|| {
            mask::BirthMask::execution()?;
            let (mut execution, wake) = ExecutionThread::new_with_wake()?;
            execution.bind_interrupt(interrupt)?;
            let applied_nice = self.current_nice.load(Ordering::Acquire);
            // SAFETY: 目标 0 指当前线程，优先级来自已校验的引导配置或同步后的目标 nice。
            if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, applied_nice) } != 0 {
                log::warn!(
                    "native priority unchanged (nice={applied_nice}): {}",
                    io::Error::last_os_error()
                );
            }
            filter::install()?;
            Ok::<_, io::Error>((execution, Arc::new(wake), applied_nice))
        })();
        let (mut execution, wake, applied_nice) = match execution {
            Ok(triple) => triple,
            Err(error) => {
                let _ = ready.send(Err(error));
                return Ok(());
            }
        };
        // 由新线程自身先登记 wake 再发布 TID 与进入消费循环，消除 RunControl::suspend() 漏唤醒竞态。
        self.wakes
            .lock()
            .expect("native wake list poisoned")
            .push(Arc::downgrade(&wake));
        if ready
            .send(Ok((
                rustix::thread::gettid().as_raw_pid(),
                wake,
                applied_nice,
            )))
            .is_err()
        {
            return Ok(());
        }
        let mut thread = protocol::Thread::new(self.protocol.queue(), id);
        self.service(|| {
            self.run(&mut thread, &mut execution).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("hosted execution thread id={id}: {error}"),
                )
            })
        })
    }
}
