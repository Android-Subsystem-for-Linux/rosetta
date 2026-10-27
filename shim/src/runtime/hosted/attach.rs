use super::*;
use crate::{
    bootstrap::Bootstrap,
    runtime::{Arena, control::ControlServer, files::Table, memory::AddressSpace, syscall},
    target::{A64Features, Target, X64AddressWidth},
};
use std::{path::PathBuf, thread};

static ATTACHED: Mutex<bool> = Mutex::new(false);
const DEFAULT_CAPACITY: u64 = 256 << 30;

impl Executor {
    pub(super) fn attach(
        config: Vec<u8>,
        mut fds: Vec<OwnedFd>,
        trusted_uid: u32,
        data_dir: String,
    ) -> io::Result<Arc<Self>> {
        let mut attached = ATTACHED.lock().expect("hosted attachment poisoned");
        if *attached || fds.len() != 3 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let data_dir = PathBuf::from(data_dir);
        if !data_dir.is_absolute() || data_dir.as_os_str().as_encoded_bytes().contains(&0) {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let config = Bootstrap::decode(config.as_slice())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        config.validate_hosted()?;
        let capacity = if config.minimum_capacity == 0 {
            DEFAULT_CAPACITY
        } else {
            config.minimum_capacity
        };
        if capacity > config.stub_start {
            return Err(io::Error::from_raw_os_error(libc::ENOMEM));
        }
        let capacity =
            usize::try_from(capacity).map_err(|_| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
        let kill = KillReceiver::bind(fds.pop().expect("kill FD"))?;
        let control_fd = fds.pop().expect("control FD");
        let control_cancel = rustix::io::fcntl_dupfd_cloexec(&control_fd, 0)?;
        let files = Arc::new(Table::seeded(
            config.memory_file_id as u64,
            config.memory_descriptor_id,
            Arc::new(fds.pop().expect("memory FD")),
        )?);
        let memory = files.get(config.memory_file_id as u64)?;
        let mut space = AddressSpace::new(
            capacity,
            config.stub_start..config.stub_end,
            Arc::clone(&files),
        )?;
        for (page, protection) in [
            (0, libc::PROT_READ),
            (1, libc::PROT_READ | libc::PROT_WRITE),
        ] {
            unsafe {
                space.map([
                    config.syscall_stub_address + page * AddressSpace::PAGE_SIZE,
                    AddressSpace::PAGE_SIZE,
                    protection as u64,
                    (libc::MAP_FIXED | libc::MAP_SHARED) as u64,
                    config.memory_file_id as u64,
                    config.syscall_file_offset + page * AddressSpace::PAGE_SIZE,
                ])
            }
            .map_err(io::Error::other)?;
        }
        let message = unsafe {
            syscall::Message::new(
                &mut space,
                config.syscall_stub_address,
                &memory,
                config.syscall_file_offset,
            )
        }?;
        let target = Target::new(
            Arena::host_features(),
            A64Features::new(
                config.hwcap1 & libc::HWCAP_DIT != 0,
                config.hwcap1 & libc::HWCAP_ATOMICS != 0,
            ),
        )
        .map_err(io::Error::other)?
        .with_x64_address_width(X64AddressWidth::Bits48);
        let state = Arc::new(State::new(config, space, message, files, target, data_dir)?);
        let control = ControlServer::start(control_fd, trusted_uid, Arc::clone(&state.files))?;
        log::debug!(
            "hosted attached: dataDir={} (persistent cache not active)",
            state.data_dir.display()
        );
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
                    let result =
                        futures_lite::future::block_on(async { control.await?.run().await });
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
}
