use shim::{
    backend::Compiler,
    runtime::{
        Arena, Executable,
        files::{FileResource, Table},
        memory::AddressSpace,
    },
    source::{Isa, Source},
    target::{A64Features, Target},
};
use std::{
    collections::BTreeMap,
    io,
    os::fd::{FromRawFd, OwnedFd},
    sync::Arc,
};

pub(super) const STUB: u64 = 1 << 47;
pub(super) const PC: u64 = 0x10000;

pub(super) struct Layout {
    pub queue: u64,
    pub contexts: u64,
    pub message: u64,
    code: u64,
    file_size: u64,
}

impl Layout {
    pub fn parse() -> io::Result<Self> {
        let invalid = || io::Error::from_raw_os_error(libc::EINVAL);
        let mut fields = BTreeMap::new();
        for argument in std::env::args().skip(1) {
            let (name, value) = argument.split_once('=').ok_or_else(invalid)?;
            let value = value.parse::<u64>().map_err(|_| invalid())?;
            if fields.insert(name.to_owned(), value).is_some() {
                return Err(invalid());
            }
        }
        let mut take = |name| fields.remove(name).ok_or_else(invalid);
        let queue = take("--queue-offset")?;
        let queue_length = take("--queue-length")?;
        let contexts = take("--context-offset")?;
        let context_length = take("--context-length")?;
        let message = take("--message-offset")?;
        let code = take("--code-offset")?;
        let file_size = take("--file-size")?;
        if !fields.is_empty()
            || [
                queue,
                queue_length,
                contexts,
                context_length,
                message,
                code,
                file_size,
            ]
            .iter()
            .any(|n| !n.is_multiple_of(4096))
            || queue != 0
            || queue_length == 0
            || context_length == 0
            || queue.checked_add(queue_length) != Some(contexts)
            || contexts.checked_add(context_length) != Some(message)
            || message.checked_add(4096) != Some(code)
            || code.checked_add(4096) != Some(file_size)
        {
            return Err(invalid());
        }
        Ok(Self {
            queue,
            contexts,
            message,
            code,
            file_size,
        })
    }

    pub fn prepare(&self) -> io::Result<(AddressSpace, Arc<FileResource>, Arc<Executable>)> {
        let file = Arc::new(unsafe { OwnedFd::from_raw_fd(3) });
        let table = Arc::new(Table::seeded(10, 1, file)?);
        let resource = table.get(10)?;
        let end = STUB
            .checked_add(self.file_size)
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
        let mut space = AddressSpace::new(0x20000, STUB..end, table)?;
        for (address, length, protection, offset) in [
            (STUB, self.file_size, libc::PROT_READ | libc::PROT_WRITE, 0),
            (PC, 4096, libc::PROT_READ | libc::PROT_EXEC, self.code),
        ] {
            unsafe {
                space.map([
                    address,
                    length,
                    protection as u64,
                    (libc::MAP_SHARED | libc::MAP_FIXED) as u64,
                    10,
                    offset,
                ])
            }
            .map_err(io::Error::other)?;
        }
        let host = space.host_address(PC, 16)?;
        // 测试调用者冻结该代码页直到本会话退出；经真实Source/Compiler发射，
        // 不在peer中手算 guest 运算或调用原生函数代替翻译。
        let bytes = unsafe { std::slice::from_raw_parts(host as *const u8, 16) };
        let target = Target::new(
            A64Features::new(false, false),
            A64Features::new(false, false),
        )
        .map_err(io::Error::other)?;
        let artifact = Compiler::compile(
            Source::new(Isa::A64, PC, bytes).map_err(io::Error::other)?,
            target,
        )
        .map_err(io::Error::other)?;
        if let Ok(directory) = std::env::var("SHIM_EMIT_DIR") {
            let directory = std::path::Path::new(&directory);
            std::fs::create_dir_all(directory)?;
            std::fs::write(directory.join("queue.code"), artifact.code())?;
            std::fs::write(directory.join("queue.source"), bytes)?;
            std::fs::write(
                directory.join("queue.points"),
                format!("{:#?}", artifact.state_points()),
            )?;
        }
        let code = Arena::new(65536)?.publish(Arc::new(artifact))?;
        Ok((space, resource, code))
    }
}
