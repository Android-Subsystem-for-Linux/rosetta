mod mask;

use super::*;
use crate::runtime::{ExecutionThread, filter, queue};
use std::{sync::mpsc, thread};

impl Executor {
    pub(super) fn create(&self, id: u32, interrupt: OwnedFd) -> io::Result<i32> {
        // 冷生命周期操作串行；不持句柄表或 AS 锁等待出生回执。
        let _serial = self.close_serial.lock().expect("hosted lifecycle poisoned");
        let message_address = self
            .state
            .config
            .message_address(id)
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
        let (start, gate) = mpsc::sync_channel(1);
        let (sender, receiver) = mpsc::sync_channel(1);
        let service = Arc::clone(&self.state);
        let mask = mask::BirthMask::block()?;
        let join = thread::Builder::new()
            .name(format!("a64-exec-{id}"))
            .spawn(move || {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    service.native(id, message_address, interrupt, sender, gate)
                })) {
                    Ok(result) => result,
                    Err(_) => {
                        log::error!("hosted native thread panicked: id={id}");
                        std::process::abort()
                    }
                }
            });
        drop(mask);
        let join = join?;
        match receiver.recv() {
            Ok(Ok((tid, wake))) => {
                self.state
                    .wakes
                    .lock()
                    .expect("native wake list poisoned")
                    .push(Arc::downgrade(&wake));
                self.threads
                    .lock()
                    .expect("native handles poisoned")
                    .insert(
                        id,
                        NativeThread {
                            start: Some(start),
                            join,
                            _wake: wake,
                        },
                    );
                Ok(tid)
            }
            result => {
                let error = match result {
                    Ok(Err(error)) => error,
                    Err(_) => io::Error::from_raw_os_error(libc::ECANCELED),
                    Ok(Ok(_)) => unreachable!(),
                };
                drop(start);
                let joined = join
                    .join()
                    .map_err(|_| io::Error::other("native bootstrap panicked"))?;
                joined?;
                Err(error)
            }
        }
    }

    pub(super) fn start(&self, id: u32) -> io::Result<()> {
        let _serial = self.close_serial.lock().expect("hosted lifecycle poisoned");
        if self.state.control.is_stopping() {
            return Err(io::Error::from_raw_os_error(libc::ECANCELED));
        }
        let start = self
            .threads
            .lock()
            .expect("native handles poisoned")
            .get_mut(&id)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))?
            .start
            .take()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EALREADY))?;
        let (reply, receive) = mpsc::sync_channel(1);
        start
            .send(Start { reply })
            .map_err(|_| io::Error::from_raw_os_error(libc::ESRCH))?;
        receive
            .recv()
            .map_err(|_| io::Error::from_raw_os_error(libc::ESRCH))?
    }
}

impl State {
    fn native(
        self: &Arc<Self>,
        id: u32,
        message_address: u64,
        interrupt: OwnedFd,
        ready: mpsc::SyncSender<io::Result<(i32, Arc<Wake>)>>,
        start: mpsc::Receiver<Start>,
    ) -> io::Result<()> {
        let execution = (|| {
            mask::BirthMask::execution()?;
            let (mut execution, wake) = ExecutionThread::new_with_wake()?;
            execution.bind_interrupt(interrupt)?;
            // SAFETY: 目标 0 指当前线程，优先级来自已校验的引导配置。
            if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, self.config.thread_priority) } != 0
            {
                log::warn!("native priority unchanged: {}", io::Error::last_os_error());
            }
            filter::install()?;
            Ok::<_, io::Error>((execution, Arc::new(wake)))
        })();
        let (mut execution, wake) = match execution {
            Ok(pair) => pair,
            Err(error) => {
                let _ = ready.send(Err(error));
                return Ok(());
            }
        };
        if ready
            .send(Ok((rustix::thread::gettid().as_raw_pid(), wake)))
            .is_err()
        {
            return Ok(());
        }
        let Ok(start) = start.recv() else {
            return Ok(());
        };
        let mut thread = match self.bind_thread(id, message_address) {
            Ok(thread) => thread,
            Err(error) => {
                let _ = start.reply.send(Err(error));
                return Ok(());
            }
        };
        if start.reply.send(Ok(())).is_err() {
            return Ok(());
        }
        self.service(|| {
            self.run(&mut thread, &mut execution).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("hosted execution thread id={id}: {error}"),
                )
            })
        })
    }

    fn bind_thread(&self, id: u32, message_address: u64) -> io::Result<queue::Thread<'_>> {
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let memory = self.files.get(self.config.memory_file_id as u64)?;
        let queue = if let Some(queue) = self.queue.get() {
            queue
        } else {
            // SAFETY: Sentry 独占队列的生产端，协议映射由 State 持有至所有执行线程退出。
            let queue = unsafe {
                queue::Queue::new(
                    &mut space,
                    self.config.context_queue(),
                    self.config.context_region(),
                    &memory,
                    self.config.deep_sleep_ticks,
                )
            }?;
            self.queue.get_or_init(|| queue)
        };
        // SAFETY: Start 已交付，线程独占创建时选定的槽，绑定的映射存活至线程退出。
        unsafe { queue::Thread::new(queue, &mut space, message_address, id, &memory) }
    }
}
