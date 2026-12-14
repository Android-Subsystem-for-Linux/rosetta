use super::*;
use crate::{
    bootstrap::Bootstrap,
    runtime::{Arena, files::Table, memory::AddressSpace, syscall},
    state::JumpLayout,
    target::{A64Features, Target, X64AddressWidth},
};
use std::{os::fd::OwnedFd, path::PathBuf, thread};

static ATTACHED: Mutex<bool> = Mutex::new(false);
const DEFAULT_CAPACITY: u64 = 336 << 30;
const MAXIMUM_CAPACITY: u64 = 1 << JumpLayout::GUEST_BITS;
const _: () = assert!(DEFAULT_CAPACITY <= MAXIMUM_CAPACITY);

impl Executor {
    pub(super) fn attach(
        config: &[u8],
        memory: OwnedFd,
        kill: OwnedFd,
        cache_directory: Option<PathBuf>,
    ) -> io::Result<Attached> {
        let mut attached = ATTACHED.lock().expect("hosted attachment poisoned");
        if *attached {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let config = Bootstrap::decode(config)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        Self::attach_stage(
            "validate hosted bootstrap",
            config
                .validate()
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error)),
        )?;
        let capacity = if config.minimum_capacity == 0 {
            DEFAULT_CAPACITY
        } else {
            config.minimum_capacity
        };
        if capacity > Bootstrap::STUB_START || capacity > MAXIMUM_CAPACITY {
            return Err(io::Error::from_raw_os_error(libc::ENOMEM));
        }
        let capacity =
            usize::try_from(capacity).map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let kill = Self::attach_stage("bind termination pipe", KillReceiver::bind(kill))?;
        let files = Arc::new(Self::attach_stage(
            "seed memory descriptor table",
            Table::seeded(
                config.memory_file_id as u64,
                config.memory_descriptor_id,
                Arc::new(memory),
            ),
        )?);
        let mut space = Self::attach_stage(
            "reserve guest and stub address spaces",
            AddressSpace::new(capacity, config.stub_range(), Arc::clone(&files)),
        )?;
        let syscall_stub_address = config.syscall_stub_address();
        let message = Self::attach_stage(
            &format!("map syscall message pages at {syscall_stub_address:#x}"),
            // SAFETY: `space` 已成功保留整个 stub 逻辑区间且 `memory_file_id` 刚由上方 seeded 注册，
            // `syscall_file_offset` 已通过 `Bootstrap::validate` 页对齐校验。
            unsafe {
                syscall::Message::new(
                    &mut space,
                    syscall_stub_address,
                    config.memory_file_id as u64,
                    config.syscall_file_offset,
                )
            },
        )?;
        let target = Target::new(
            Arena::host_features(),
            A64Features::new(
                config.hwcap1 & libc::HWCAP_DIT != 0,
                config.hwcap1 & libc::HWCAP_ATOMICS != 0,
            ),
        )
        .map_err(io::Error::other)?
        .with_x64_address_width(X64AddressWidth::Bits48);
        let state = Arc::new(Self::attach_stage(
            "initialize executor state",
            State::new(config, space, message, files, target, cache_directory),
        )?);
        let proc_fd_dir = Self::attach_stage(
            "open /proc/self/fd",
            rustix::fs::openat(
                rustix::fs::CWD,
                c"/proc/self/fd",
                rustix::fs::OFlags::RDONLY
                    | rustix::fs::OFlags::DIRECTORY
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(io::Error::from),
        )?;
        let proc_limits_file = Self::attach_stage(
            "open /proc/self/limits",
            rustix::fs::openat(
                rustix::fs::CWD,
                c"/proc/self/limits",
                rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(io::Error::from),
        )?;
        let mut executor = Self {
            state,
            ready: Ready {
                capacity: capacity as u64,
                pid: std::process::id() as i32,
                syscall_tid: 0,
            },
            threads: Mutex::new(BTreeMap::new()),
            services: Mutex::new(Vec::new()),
            close_serial: Mutex::new(()),
            _kill: kill,
        };
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let service = Arc::clone(&executor.state);
        let syscall = thread::Builder::new()
            .name("a64-syscall".into())
            .spawn(move || {
                service.service(|| {
                    send.send(rustix::thread::gettid().as_raw_pid())
                        .map_err(|_| io::Error::from_raw_os_error(libc::ECANCELED))?;
                    // SAFETY: `service.message` 在 `State` 存续期间映射到本地址空间，且只有本线程服务该双页。
                    unsafe {
                        service.message.serve(&service.control, |number, args| {
                            service.dispatch(number, args)
                        })
                    }
                })
            })?;
        executor
            .services
            .get_mut()
            .expect("new services")
            .push(syscall);
        executor.ready.syscall_tid = receive
            .recv()
            .map_err(|_| io::Error::from_raw_os_error(libc::ECANCELED))?;
        *attached = true;
        Ok(Attached {
            executor: Arc::new(executor),
            proc_fd_dir,
            proc_limits_file,
        })
    }

    fn attach_stage<T>(stage: &str, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|error| io::Error::new(error.kind(), format!("{stage}: {error}")))
    }
}
