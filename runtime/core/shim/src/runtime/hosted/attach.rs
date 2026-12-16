use super::*;
use crate::{
    bootstrap::Bootstrap,
    runtime::{Arena, files::Table, memory::AddressSpace, protocol::ProtocolRegion},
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
        let (config, capacity) = Self::decode_bootstrap(config)?;
        let kill = Self::attach_stage("bind termination pipe", KillReceiver::bind(kill))?;
        let state = Self::build_state(config, capacity, memory, cache_directory)?;
        let (proc_fd_dir, proc_limits_file) = Self::open_proc_handles()?;
        let (syscall, syscall_tid) = Self::spawn_syscall_service(Arc::clone(&state))?;
        let executor = Self {
            state,
            ready: Ready {
                capacity: capacity as u64,
                pid: std::process::id() as i32,
                syscall_tid,
            },
            threads: Mutex::new(BTreeMap::new()),
            services: Mutex::new(vec![syscall]),
            close_serial: Mutex::new(()),
            _kill: kill,
        };
        *attached = true;
        Ok(Attached {
            executor: Arc::new(executor),
            proc_fd_dir,
            proc_limits_file,
        })
    }

    fn decode_bootstrap(config: &[u8]) -> io::Result<(Bootstrap, usize)> {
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
        Ok((config, capacity))
    }

    fn build_state(
        config: Bootstrap,
        capacity: usize,
        memory: OwnedFd,
        cache_directory: Option<PathBuf>,
    ) -> io::Result<Arc<State>> {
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
        let memory_resource = Self::attach_stage(
            "lookup seeded memory descriptor",
            files.get(config.memory_file_id as u64),
        )?;
        let protocol = Self::attach_stage(
            &format!(
                "map contiguous protocol region at offset {:#x}",
                config.protocol_file_offset
            ),
            // SAFETY: `space` 已保留整个 stub 区间，`memory_file_id` 刚注册，`protocol_file_offset` 已校验。
            unsafe {
                ProtocolRegion::map(
                    &mut space,
                    config.memory_file_id as u64,
                    config.protocol_file_offset,
                    &memory_resource,
                    config.deep_sleep_ticks,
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
        Ok(Arc::new(Self::attach_stage(
            "initialize executor state",
            State::new(config, space, protocol, files, target, cache_directory),
        )?))
    }

    fn open_proc_handles() -> io::Result<(OwnedFd, OwnedFd)> {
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
        Ok((proc_fd_dir, proc_limits_file))
    }

    fn spawn_syscall_service(
        service: Arc<State>,
    ) -> io::Result<(thread::JoinHandle<io::Result<()>>, i32)> {
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let syscall = thread::Builder::new()
            .name("a64-syscall".into())
            .spawn(move || {
                service.service(|| {
                    send.send(rustix::thread::gettid().as_raw_pid())
                        .map_err(|_| io::Error::from_raw_os_error(libc::ECANCELED))?;
                    // SAFETY: `service.protocol` 在 `State` 存续期间固定映射，且只有本线程服务映射通道。
                    unsafe {
                        service
                            .protocol
                            .mapping()
                            .serve(&service.control, |number, args| {
                                service.dispatch(number, args)
                            })
                    }
                })
            })?;
        let syscall_tid = receive
            .recv()
            .map_err(|_| io::Error::from_raw_os_error(libc::ECANCELED))?;
        Ok((syscall, syscall_tid))
    }

    fn attach_stage<T>(stage: &str, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|error| io::Error::new(error.kind(), format!("{stage}: {error}")))
    }
}
