mod compile;
mod fault;
mod fold;

use super::*;
use crate::{
    frontend::{Block, DecodeError, Scan},
    runtime::{Executable, ExecutionThread, Fault, JumpTables, Stop},
    source::{Isa, Source},
};

/// 取得来源前在 Code 锁内记下的编译条件；revision 变化说明其间有失效事件，编译结果作废。
struct Conditions {
    /// attach 时的编译条件，决定取码使用的 A64 特性。
    target: Target,
    /// 本 ISA 的编译条件。
    compile: Target,
    revision: u64,
    /// 可以查询持久缓存：编译条件是 attach 的那组，入口页也没有被改写过。
    persistent: bool,
}

pub(super) enum Entry {
    Code(Arc<Executable>, u64, Arc<JumpTables>),
    Event(Stop),
    Retry,
    /// 代码区满额：携带发现满额时的回收代际，在写许可下合并同代回收后重试。
    Full(u64),
}

impl State {
    /// `written` 是写故障后待重试的 store 将写入的页。重试必须在该页可写时执行，
    /// 且 store 之后的指令要按写入后的字节译码：入口在该页上或现有产物依赖
    /// 该页时，只按当前字节译这一条执行。否则走普通入口；新编译的产物若仍
    /// 依赖该页，会再次写故障并在目录中命中上一种情况。
    pub(super) fn entry(
        &self,
        execution: &mut ExecutionThread,
        pc: u64,
        isa: Isa,
        written: Option<u64>,
    ) -> io::Result<Entry> {
        if isa == Isa::A64 && !pc.is_multiple_of(4) {
            return Ok(Entry::Event(Stop::Fault(Fault::software(
                libc::SIGBUS,
                libc::BUS_ADRALN,
                pc,
            ))));
        }
        // 跳转表里的产物就是生成码衔接时会进入的产物：映射编辑与写入在撤下准入后
        // 才生效，入口权限与来源仍成立。
        if written.is_none()
            // SAFETY: run 循环在调用前取得执行许可，直到本次执行结束。
            && let Some(current) = unsafe { self.admissions.get(isa, pc) }
        {
            return Ok(Entry::Code(
                current,
                self.window_base,
                Arc::clone(self.admissions.tables()),
            ));
        }
        // 映射和产物统一按 AS→Code 取锁。实际入口权限与依赖前部是两件事。
        let space = self.space.lock().expect("hosted address space poisoned");
        let base = space.window_base()?;
        let mapping = space.mapping(pc)?;
        if mapping
            .as_ref()
            .is_none_or(|mapping| mapping.protection & libc::PROT_EXEC == 0)
        {
            return Ok(Entry::Event(Stop::Fault(Self::unmapped_instruction(
                pc,
                mapping.is_some(),
            ))));
        }
        let mut space = space;
        let mut code = self.code.lock().expect("hosted code poisoned");
        let page = pc / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
        if let Some(written) = written
            && (page == written
                || code.get(pc, isa).is_some_and(|current| {
                    Code::depends_on(&current, written..written + AddressSpace::PAGE_SIZE)
                }))
            && let Some(step) = self.single_step(&space, &mut code, pc)?
        {
            return Ok(match step {
                Some(executable) => Entry::Code(executable, base, code.tables()),
                None => Entry::Full(code.arena_epoch()),
            });
        }
        if let Some(current) = Self::admitted(&mut space, &mut code, pc, isa)? {
            return Ok(Entry::Code(current, base, code.tables()));
        }
        let compile = code.target_for(isa);
        let conditions = Conditions {
            target: code.target,
            compile,
            revision: code.revision(),
            persistent: compile == code.target && !code.rewritten_page(pc),
        };
        drop(code);
        let source = match self.initial_source(execution, space, pc, isa)? {
            Ok(source) => source,
            Err(stop) => return Ok(Entry::Event(stop)),
        };
        self.compile_source(source, pc, conditions, base)
    }

    fn initial_source(
        &self,
        execution: &mut ExecutionThread,
        space: std::sync::MutexGuard<'_, AddressSpace>,
        pc: u64,
        isa: Isa,
    ) -> io::Result<Result<Source, Stop>> {
        if let Some(binding) = space.execution_entry(pc, isa)? {
            // x64 只能经映像的 enter 进入，编译入口前先按映像配置选定 x64 编译条件，
            // 跳转表里就没有按另一组条件编译的 x64 入口。已准入的入口与当前配置一致，
            // 映像或配置变化时由入场核对撤销并回到这里。
            self.code
                .lock()
                .expect("hosted code poisoned")
                .select_x64(binding.config)?;
            return Ok(Ok(
                Source::for_execution_entry(pc, binding).expect("aligned execution entry")
            ));
        }
        let page = pc / AddressSpace::PAGE_SIZE * AddressSpace::PAGE_SIZE;
        let base = space.window_base()?;
        // 当前页中早于入口的分支目标同样可以组成区域；页边界仍是冷取码边界。
        let bytes = space.read_code(page, AddressSpace::PAGE_SIZE as usize);
        drop(space);
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(error) if error.raw_os_error() == Some(libc::EFAULT) => Vec::new(),
            Err(error) => return Err(error),
        };
        let instruction_bytes = if isa == Isa::A64 { 4 } else { 1 };
        let (start, mut bytes) = if bytes.len() >= (pc - page) as usize + instruction_bytes {
            (page, bytes)
        } else {
            // 短读未到真实入口时，只用入口的实际故障探针；不能把它标成页首。
            match self.fetch_fault(execution, pc, base)? {
                Ok(word) => (pc, word),
                Err(stop) => return Ok(Err(stop)),
            }
        };
        if isa == Isa::A64 {
            bytes.truncate(bytes.len() & !3);
        }
        Ok(Ok(
            Source::new(isa, start, bytes).expect("complete guest source prefix")
        ))
    }

    fn compile_source(
        &self,
        source: Source,
        pc: u64,
        conditions: Conditions,
        base: u64,
    ) -> io::Result<Entry> {
        let isa = source.isa();
        let block = match self.source_block(pc, source, conditions.target) {
            Ok(Some(block)) => block,
            Ok(None) => return Ok(Entry::Retry),
            Err(compile::Error::Decode(DecodeError::Invalid { pc: at, .. })) if at == pc => {
                return Ok(Entry::Event(Stop::Fault(Fault::software(
                    libc::SIGILL,
                    linux_raw_sys::general::ILL_ILLOPC as i32,
                    pc,
                ))));
            }
            Err(compile::Error::Decode(error)) => {
                return Err(io::Error::new(io::ErrorKind::Unsupported, error));
            }
            Err(compile::Error::Read(error)) => return Err(error),
        };
        // 折叠要在 AS 锁下读取 guest 数据，可能折叠的产物在锁内编译。其余产物只取决于
        // 来源字节与编译条件，在锁外查持久缓存或编译：持锁编译时，其他线程的入场与
        // 发布都会排在它后面。
        let prepared = if Self::may_fold(&block) {
            Err(block)
        } else {
            let persistent = conditions.persistent && block.source().reads().is_empty();
            Ok(self
                .translator
                .translate(block, conditions.compile, persistent)?)
        };
        let mut space = self.space.lock().expect("hosted address space poisoned");
        let mut code = self.code.lock().expect("hosted code poisoned");
        if code.revision() != conditions.revision {
            return Ok(Entry::Retry);
        }
        if let Some(current) = Self::admitted(&mut space, &mut code, pc, isa)? {
            return Ok(Entry::Code(current, base, code.tables()));
        }
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(block) => {
                let block = Self::fold(&mut space, code.bridge_cache(), block)?;
                let target = code.target_for(isa);
                let persistent = code.persistent(block.source(), target);
                self.translator.translate(block, target, persistent)?
            }
        };
        if isa.watches_code_writes() {
            // 先去掉写权限再核对字节：其后的写入必然故障，此前的写入由核对发现。
            for segment in prepared.source().segments() {
                space.watch_code(segment.start()..segment.end())?;
            }
            let unchanged = prepared.source().segments().iter().all(|segment| {
                space
                    .read_source_bytes(segment.start(), segment.bytes().len())
                    .is_ok_and(|bytes| *bytes == *segment.bytes())
            });
            if !unchanged {
                return Ok(Entry::Retry);
            }
        }
        // permit 已阻止映射编辑；发布不持 AS，Code 发布不再反取 AS。
        drop(space);
        let executable = match code.publish_prepared(prepared) {
            Err(error) if error.kind() == io::ErrorKind::OutOfMemory && !code.is_empty() => {
                return Ok(Entry::Full(code.arena_epoch()));
            }
            result => result?,
        };
        code.admit_native(&executable)?;
        Ok(Entry::Code(executable, base, code.tables()))
    }

    /// 目录中的产物仍成立时准入并返回。仍在跳转表中的产物自准入以来没有
    /// 失效事件，直接使用；其余的先对需要写监视的来源页与折叠数据的页去写，再由
    /// validate 核对字节，来源或数据已变的在此撤销，其他线程不必等待。数据页已不能
    /// 折叠（写故障达到预算或不再可写）时同样撤销，按当前字节不折叠地重编。
    fn admitted(
        space: &mut AddressSpace,
        code: &mut Code,
        pc: u64,
        isa: Isa,
    ) -> io::Result<Option<Arc<Executable>>> {
        let Some(current) = code.get(pc, isa) else {
            return Ok(None);
        };
        if code.is_admitted(&current) {
            return Ok(Some(current));
        }
        if isa.watches_code_writes() {
            for (start, bytes) in current.source_segments() {
                space.watch_code(start..start + bytes.len() as u64)?;
            }
        }
        for segment in current.source_reads() {
            if !space.watch_data(segment.start()..segment.end())? {
                code.revoke(pc, isa);
                return Ok(None);
            }
        }
        // native 已放行同步信号并登记执行线程；permit 与 AS 锁稳定映射。
        let current = unsafe { code.validate(space, pc, isa) };
        if let Some(current) = &current {
            code.admit_native(current)?;
        }
        Ok(current)
    }

    /// 按当前字节只译一条 x64 指令，执行一次即弃，不准入原生索引；本条写入
    /// 本页后续字节时，下一条从分派器按新字节译码。对应 Box64 写故障命中
    /// 当前块时退出到解释器执行。返回 None 表示无法完整取得这条指令，交给
    /// 普通取码路径报告故障；Some(None) 表示代码区满。
    fn single_step(
        &self,
        space: &AddressSpace,
        code: &mut Code,
        pc: u64,
    ) -> io::Result<Option<Option<Arc<Executable>>>> {
        const LONGEST: usize = 15;
        let Ok(bytes) = space.read_code(pc, LONGEST) else {
            return Ok(None);
        };
        let Ok(instruction) =
            crate::frontend::decode(Isa::X64, &bytes, pc, code.target.guest_a64())
        else {
            return Ok(None);
        };
        let source = Source::new(Isa::X64, pc, &bytes[..usize::from(instruction.length)])
            .expect("decoded x64 instruction");
        match code.publish_transient(source) {
            Ok(executable) => Ok(Some(Some(executable))),
            Err(error) if error.kind() == io::ErrorKind::OutOfMemory && !code.is_empty() => {
                Ok(Some(None))
            }
            Err(error) => Err(error),
        }
    }
}
