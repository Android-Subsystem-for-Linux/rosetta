//! 原生 A64 参照路径:完整寄存器入口,BRK 终结,产品信号现场回译。
//! 不在宿主执行 guest syscall,不修改硬件 TPIDR。
use a64shim::{
    abi::{GuestImage, GuestPc, HostAddress, ThreadHandle, engine::EngineTlb},
    arena::lifecycle::{ExecutableCache, Symbols},
    isa::{self, Action, Base, Reg, RegSet, encode::Encoder},
    runtime::{asm, signal, sys},
    translate::{
        Emission, EntryContract, FaultRecipe, RecoveryState, RuntimeSymbol, ValueLocation,
    },
};
use std::sync::Arc;

struct ReferenceSymbols(u64);
impl Symbols for ReferenceSymbols {
    fn window_base(&self) -> u64 {
        self.0
    }
    fn address(&self, _symbol: RuntimeSymbol) -> Option<HostAddress> {
        None
    }
}

pub struct Outcome {
    pub image: GuestImage,
    pub signal_info: [u8; 128],
    pub error: u64,
}

pub fn run(
    image: GuestImage,
    words: Vec<u32>,
    base: HostAddress,
    capacity: u64,
) -> Result<GuestImage, String> {
    Ok(run_outcome(image, words, base, capacity)?.image)
}

pub fn run_outcome(
    image: GuestImage,
    words: Vec<u32>,
    base: HostAddress,
    capacity: u64,
) -> Result<Outcome, String> {
    let end = image
        .pc
        .checked_add(words.len() as u64 * 4)
        .ok_or("参照源码范围溢出")?;
    // 原生参照单独核对 ADR 与寄存器复制,不调用产品的常量分析。
    // 只接受来源明确的区域内 BR;输入均是仓内固定指令 fixture。
    let mut pointers = [None; 31];
    for (index, word) in words.iter().enumerate() {
        let pc = image.pc + index as u64 * 4;
        let decoded = isa::decode(*word, pc);
        let is_adr = word & 0x9f000000 == 0x10000000;
        if is_adr {
            let bits = (((word >> 5) & 0x7ffff) << 2) | ((word >> 29) & 3);
            let delta = (i64::from(bits) << 43) >> 43;
            let target = pc.wrapping_add_signed(delta);
            if target < image.pc || target > end || target & 3 != 0 {
                return Err("原生 ADR 目标不在参照程序内".into());
            }
            if word & 31 != 31 {
                pointers[(word & 31) as usize] = Some(target);
            }
        } else if word & 0xffe0ffe0 == 0xaa0003e0 {
            let source = ((word >> 16) & 31) as usize;
            if word & 31 != 31 {
                pointers[(word & 31) as usize] = pointers.get(source).copied().flatten();
            }
        } else if !matches!(decoded.action, Action::Branch(_)) {
            for (reg, value) in pointers.iter_mut().enumerate() {
                if decoded.touches.contains(Reg::new(reg as u8).unwrap()) {
                    *value = None;
                }
            }
        }
        match decoded.action {
            Action::Syscall
            | Action::TpidrRead(_)
            | Action::TpidrReadOnly(_)
            | Action::TpidrWrite(_)
            | Action::Literal { .. } => {
                return Err("原生参照不执行 syscall、宿主 TLS 或需额外重定位的指令".into());
            }
            Action::PcRelative { .. } if !is_adr => return Err("原生参照不接受 ADRP".into()),
            Action::Branch(branch) => {
                let target = match branch {
                    isa::Branch::Direct {
                        target,
                        link: false,
                    }
                    | isa::Branch::Condition { target, .. }
                    | isa::Branch::Compare { target, .. }
                    | isa::Branch::Test { target, .. } => target,
                    isa::Branch::Indirect {
                        reg,
                        link: false,
                        returning: false,
                    } => pointers
                        .get(reg.index() as usize)
                        .copied()
                        .flatten()
                        .ok_or("原生 BR 没有已核对的 ADR 来源")?,
                    _ => return Err("原生参照不接受调用和动态入口".into()),
                };
                if target < image.pc || target > end {
                    return Err("原生参照分支目标不在同一程序内".into());
                }
            }
            _ => {}
        }
    }
    let worker = std::thread::Builder::new()
        .name("a64-reference".into())
        .spawn(move || {
            let cache = Arc::new(ExecutableCache::new(capacity).map_err(|e| e.to_string())?);
            let mut tlb = Box::pin(EngineTlb::new(
                base.0,
                capacity,
                cache.root(),
                ThreadHandle { sysmsg_id: 0, native_tid: sys::native_tid() },
                asm::host_x18(),
            ));
            if sys::hardware_capabilities() & (1 << 24) != 0 {
                tlb.cpu_flags = a64shim::abi::engine::CPU_DIT;
            }
            let _stack = signal::AltStack::install().map_err(|e| e.to_string())?;
            let (interrupt, _writer) = sys::SignalPipe::pair().map_err(|e| e.to_string())?;
            let interrupt = sys::SignalPipe::bind(interrupt).map_err(|e| e.to_string())?;
            let registration = signal::register(tlb.as_mut(), Arc::clone(&cache), interrupt)
                .map_err(|e| e.to_string())?;
            let tlb = registration.tlb();
            let mut code = Encoder::new();
            let anchor = Reg::new(28).unwrap();
            // 原生参照不占用引擎寄存器。最后一条才把 x28 恢复成
            // guest 值;退出由 signal registry 定位 EngineTlb。
            code.load64(Reg::X16, Base::Gpr(anchor), 16 * 8);
            code.load64(Reg::X17, Base::Gpr(anchor), 17 * 8);
            code.load64(anchor, Base::Gpr(anchor), 28 * 8);
            let mut recipes = Vec::new();
            // brk #0x321 仅用于收集完成现场。
            for (index, word) in words.iter().copied().chain([0xd4206420]).enumerate() {
                let start = code.offset() as u32;
                code.raw(word);
                recipes.push(FaultRecipe {
                    start,
                    end: code.offset() as u32,
                    guest_pc: GuestPc(image.pc + index as u64 * 4),
                    state_index: 0,
                    write: matches!(isa::decode(word, 0).action, Action::Memory(memory) if memory.write),
                    instruction_fetch: false,
                    fetch_target: None,
                });
            }
            let emission = Emission {
                tier: a64shim::translate::CodeTier::Plain,
                preferred_target: None,
                additional_sources: Vec::new(),
                guest_pc: GuestPc(image.pc),
                source_bytes: (words.len() as u32 + 1) * 4,
                instruction_budget: words.len() as u32 + 1,
                source_hash: 0,
                source_words: words.iter().copied().chain([0xd4206420]).collect(),
                code: code.finish().map_err(|e| e.to_string())?,
                body_offset: 0,
                source_check_resume: None,
                relocations: Vec::new(),
                fault_recipes: recipes,
                recovery_states: vec![RecoveryState {
                    registers: core::array::from_fn(|index| {
                        ValueLocation::Hardware(Reg::new(index as u8).unwrap())
                    }),
                    sp: ValueLocation::MappedSp,
                    tpidr: ValueLocation::Image(a64shim::abi::TPIDR_OFFSET as u32),
                    vector_spills: Vec::new(),
                }],
                exits: Vec::new(),
                entry: EntryContract::canonical(None),
                touches: RegSet::default(),
                vector_dirty: true,
                root_loop: false,
            };
            let execution = cache.execution();
            let block = execution.publish(emission, &ReferenceSymbols(base.0))
                .map_err(|e| e.to_string())?;
            asm::prepare_reference(tlb, &image, block.address());
            if asm::run(tlb) != asm::Boundary::Fault {
                return Err("原生参照未通过 BRK/异常返回".into());
            }
            let (signal_info, error) = asm::signal_state(tlb);
            Ok(Outcome { image: asm::image(tlb), signal_info, error })
        })
        .map_err(|e| e.to_string())?;
    worker
        .join()
        .map_err(|_| "原生参照线程 panic".to_string())?
}
