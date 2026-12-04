use super::*;
use crate::{
    bootstrap::Bootstrap,
    runtime::{Arena, control::ControlServer, files::Table, memory::AddressSpace, syscall},
    state::JumpLayout,
    target::{A64Features, Target, X64AddressWidth},
};
use std::thread;

static ATTACHED: Mutex<bool> = Mutex::new(false);
const DEFAULT_CAPACITY: u64 = 336 << 30;
const MAXIMUM_CAPACITY: u64 = 1 << JumpLayout::GUEST_BITS;
const _: () = assert!(DEFAULT_CAPACITY <= MAXIMUM_CAPACITY);

impl Executor {
    pub(super) fn attach(
        config: Vec<u8>,
        mut fds: Vec<OwnedFd>,
        trusted_uid: u32,
        cache_directory: Option<std::path::PathBuf>,
    ) -> io::Result<Arc<Self>> {
        let mut attached = ATTACHED.lock().expect("hosted attachment poisoned");
        if *attached || fds.len() != 3 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let config = Bootstrap::decode(config.as_slice())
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
        let kill = Self::attach_stage(
            "bind termination pipe",
            KillReceiver::bind(fds.pop().expect("kill FD")),
        )?;
        let control_fd = fds.pop().expect("control FD");
        let control_cancel = Self::attach_stage(
            "duplicate control socket",
            rustix::io::fcntl_dupfd_cloexec(&control_fd, 0).map_err(Into::into),
        )?;
        let files = Arc::new(Self::attach_stage(
            "seed memory descriptor table",
            Table::seeded(
                config.memory_file_id as u64,
                config.memory_descriptor_id,
                Arc::new(fds.pop().expect("memory FD")),
            ),
        )?);
        let mut space = Self::attach_stage(
            "reserve guest and stub address spaces",
            AddressSpace::new(capacity, config.stub_range(), Arc::clone(&files)),
        )?;
        let syscall_stub_address = config.syscall_stub_address();
        let message = Self::attach_stage(
            &format!("map syscall message pages at {syscall_stub_address:#x}"),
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
        let control = Self::attach_stage(
            "start control transport",
            ControlServer::start(control_fd, trusted_uid, Arc::clone(&state.files)),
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
            control_cancel,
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
        let service = Arc::clone(&executor.state);
        let control = thread::Builder::new()
            .name("a64-control".into())
            .spawn(move || {
                service.service(|| {
                    let result = zruntime::block_on(async { control.await?.run().await });
                    // controller shutdown 同时取消握手与服务；该取消不构成意外断连。
                    if service.control.is_stopping() {
                        Ok(())
                    } else {
                        result
                    }
                })
            })?;
        executor
            .services
            .get_mut()
            .expect("new services")
            .push(control);
        *attached = true;
        Ok(Arc::new(executor))
    }

    fn attach_stage<T>(stage: &str, result: io::Result<T>) -> io::Result<T> {
        result.map_err(|error| io::Error::new(error.kind(), format!("{stage}: {error}")))
    }
}
