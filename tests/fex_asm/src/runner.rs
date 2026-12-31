//! 在 `shim` 上逐条执行 FEX-Emu ASM 用例并按位核对全部黄金寄存器真值。

use crate::{
    corpus::TestCase,
    guest_mem::{CODE_START, GuestMemory},
    xfail::FailureCategory,
};
use shim::{
    backend::{Artifact, CompileError, Compiler},
    frontend::{Block, DecodeError, MAX_SOURCE_BYTES, Scan},
    ir::ExitKind,
    runtime::{Arena, Executable, ExecutionThread, Stop},
    source::{Isa, Source},
    state::Frame,
    target::{A64Features, Target, X64AddressWidth, X64FastRound, X64TsoMode},
};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

const ARENA_BYTES: usize = 8 << 20;
const MAX_STEPS: usize = 200_000;
const HLT_OPCODE: u8 = 0xf4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaseOutcome {
    Pass,
    Fail {
        category: FailureCategory,
        detail: String,
    },
}

pub struct Runner {
    target: Target,
    native: A64Features,
    thread: ExecutionThread,
    arena: Arena,
    memory: GuestMemory,
}

#[derive(Default)]
struct RunSession {
    cache: HashMap<u64, Arc<Executable>>,
    smc_step: bool,
    tso_unaligned_pcs: BTreeSet<u64>,
}

fn host_a64_features() -> A64Features {
    // Linux arch/arm64/include/uapi/asm/hwcap.h：显式位掩码与 `shim` `runtime/arena.rs` 一致。
    const HWCAP_LRCPC: u64 = 1 << 15;
    const HWCAP_ILRCPC: u64 = 1 << 26;
    const HWCAP2_LRCPC3: u64 = 1 << 46;
    // SAFETY: `getauxval(AT_HWCAP/AT_HWCAP2)` 仅读取当前进程只读辅助向量。
    let (hwcap, hwcap2) = unsafe {
        (
            libc::getauxval(libc::AT_HWCAP),
            libc::getauxval(libc::AT_HWCAP2),
        )
    };
    A64Features::new(
        hwcap & libc::HWCAP_DIT != 0,
        hwcap & libc::HWCAP_ATOMICS != 0,
    )
    .with_crypto(hwcap & libc::HWCAP_AES != 0, hwcap & libc::HWCAP_PMULL != 0)
    .with_crc(hwcap & libc::HWCAP_CRC32 != 0)
    .with_lrcpc(
        hwcap & HWCAP_LRCPC != 0,
        hwcap & HWCAP_ILRCPC != 0,
        hwcap2 & HWCAP2_LRCPC3 != 0,
    )
}

impl Runner {
    pub fn new() -> std::io::Result<Self> {
        let native = host_a64_features();
        let guest = A64Features::new(false, false);
        let target = Target::new(native, guest)
            .map_err(std::io::Error::other)?
            .with_x64_address_width(X64AddressWidth::Bits48)
            .with_x64_fast_nan(false)
            .with_x64_fast_round(X64FastRound::Precise);
        Ok(Self {
            target,
            native,
            thread: ExecutionThread::new()?,
            arena: Arena::new(ARENA_BYTES)?,
            memory: GuestMemory::new()?,
        })
    }

    pub fn native_features(&self) -> A64Features {
        self.native
    }

    pub fn run_case(&mut self, case: &TestCase, code: &[u8]) -> CaseOutcome {
        if let Err(err) = self.memory.setup_case(case, code) {
            let _ = self.memory.reset();
            return CaseOutcome::Fail {
                category: FailureCategory::SetupError,
                detail: err.to_string(),
            };
        }
        let outcome = self.execute_and_verify(case);
        if let Err(err) = self.memory.reset() {
            panic!("failed to reset guest memory after {}: {err}", case.name);
        }
        outcome
    }

    fn execute_and_verify(&mut self, case: &TestCase) -> CaseOutcome {
        let isa = if case.is_64bit { Isa::X64 } else { Isa::X86 };
        let mut frame = Frame::new(isa);
        // Linux 用户态初始 RFLAGS 置位 IF（bit 9 = 0x200）与保留位 1（0x002）。
        frame.flags = 0x202;
        // FEX json_config_parse.py 将 EntryPoint 默认值编码为 1（意即使用默认 CODE_START）。
        frame.pc = if case.entry_point > 1 {
            case.entry_point
        } else {
            CODE_START
        };
        let target = if case.env.get("FEX_TSOENABLED").is_some_and(|v| v == "1") {
            self.target.with_x64_tso(X64TsoMode::ScalarTso)
        } else {
            self.target
        };
        let mut session = RunSession::default();

        for _ in 0..MAX_STEPS {
            let pc = frame.pc;
            let executable = match self.resolve_executable(pc, isa, target, &mut session) {
                Ok(exec) => exec,
                Err(fail) => return fail,
            };
            // SAFETY: `self.memory` 独占 32 GiB 窗口与保护带，`executable` 来自本线程存活 Arena。
            let stop = match unsafe { self.thread.run(&executable, &mut frame, self.memory.base()) }
            {
                Ok(stop) => stop,
                Err(err) => {
                    return CaseOutcome::Fail {
                        category: FailureCategory::RuntimeError,
                        detail: format!("pc={pc:#x}: {err}"),
                    };
                }
            };
            if let Some(outcome) = self.handle_stop(case, &mut frame, stop, &mut session) {
                return outcome;
            }
        }
        CaseOutcome::Fail {
            category: FailureCategory::Timeout,
            detail: format!("exceeded {MAX_STEPS} steps at pc={:#x}", frame.pc),
        }
    }

    fn resolve_executable(
        &mut self,
        pc: u64,
        isa: Isa,
        target: Target,
        session: &mut RunSession,
    ) -> Result<Arc<Executable>, CaseOutcome> {
        if session.smc_step {
            session.smc_step = false;
            return self.compile_single_step(pc, isa, target, &session.tso_unaligned_pcs);
        }
        if let Some(cached) = session.cache.get(&pc) {
            return Ok(Arc::clone(cached));
        }
        let exec = self.compile_and_watch(pc, isa, target, &session.tso_unaligned_pcs)?;
        session.cache.insert(pc, Arc::clone(&exec));
        Ok(exec)
    }

    fn handle_stop(
        &mut self,
        case: &TestCase,
        frame: &mut Frame,
        stop: Stop,
        session: &mut RunSession,
    ) -> Option<CaseOutcome> {
        match stop {
            Stop::Boundary(
                ExitKind::Fallthrough | ExitKind::Jump | ExitKind::Call | ExitKind::Return,
            ) => None,
            Stop::Boundary(ExitKind::X86SegmentLoad {
                segment,
                selector,
                length,
                pop_bytes,
            }) => {
                frame.seg_selectors[usize::from(segment)] = selector;
                let is_x86 = frame.isa() == Isa::X86;
                frame.pc = if is_x86 {
                    u64::from((frame.pc as u32).wrapping_add(u32::from(length)))
                } else {
                    frame.pc.wrapping_add(u64::from(length))
                };
                if pop_bytes != 0 {
                    frame.gpr[4] = if is_x86 {
                        u64::from((frame.gpr[4] as u32).wrapping_add(u32::from(pop_bytes)))
                    } else {
                        frame.gpr[4].wrapping_add(u64::from(pop_bytes))
                    };
                }
                None
            }
            Stop::TsoUnaligned => {
                if !session.tso_unaligned_pcs.insert(frame.pc) {
                    return Some(CaseOutcome::Fail {
                        category: FailureCategory::TsoUnalignedLoop,
                        detail: format!("repeated TsoUnaligned at pc={:#x}", frame.pc),
                    });
                }
                session.cache.clear();
                None
            }
            Stop::Boundary(ExitKind::UnsupportedInstruction) => Some(CaseOutcome::Fail {
                category: FailureCategory::RuntimeUnsupported,
                detail: format!("unsupported instruction reached at pc={:#x}", frame.pc),
            }),
            Stop::Fault(fault)
                if fault.signal() == libc::SIGSEGV
                    && fault.code() == libc::SI_KERNEL
                    && self.memory.read_u8(frame.pc) == Some(HLT_OPCODE) =>
            {
                Some(verify_registers(case, frame))
            }
            Stop::Fault(fault)
                if fault.signal() == libc::SIGSEGV
                    && fault.code() == linux_raw_sys::general::SEGV_ACCERR as i32
                    && self.memory.is_watched_code(fault.address()) =>
            {
                let page = fault.address() & !(self.memory.page_size() - 1);
                if let Err(err) = self.memory.unwatch_code_page(page) {
                    return Some(CaseOutcome::Fail {
                        category: FailureCategory::SmcError,
                        detail: err.to_string(),
                    });
                }
                session.cache.clear();
                session.smc_step = true;
                None
            }
            other => Some(CaseOutcome::Fail {
                category: FailureCategory::Fault,
                detail: format!("unexpected stop at pc={:#x}: {other:?}", frame.pc),
            }),
        }
    }

    fn compile_and_watch(
        &mut self,
        pc: u64,
        isa: Isa,
        target: Target,
        tso_unaligned_pcs: &BTreeSet<u64>,
    ) -> Result<Arc<Executable>, CaseOutcome> {
        let tso = (!tso_unaligned_pcs.is_empty()).then_some(tso_unaligned_pcs);
        let block = self.scan_block(pc, isa)?;
        let artifact = match Compiler::compile_block_tso(block, target, tso) {
            Ok(artifact) => artifact,
            Err(CompileError::Unsupported(reason)) => {
                // 多指令块遇未实现后继时按 B.1 语义退化为入口单指令重试。
                let single = self.decode_single_block(pc, isa)?;
                Compiler::compile_block_tso(single, target, tso).map_err(|err| match err {
                    CompileError::Unsupported(inner) => CaseOutcome::Fail {
                        category: FailureCategory::CompileUnsupported,
                        detail: format!("pc={pc:#x}: {inner}"),
                    },
                    other => CaseOutcome::Fail {
                        category: FailureCategory::CompileError,
                        detail: format!("pc={pc:#x}: {other} (after {reason})"),
                    },
                })?
            }
            Err(other) => {
                return Err(CaseOutcome::Fail {
                    category: FailureCategory::CompileError,
                    detail: format!("pc={pc:#x}: {other}"),
                });
            }
        };
        let pages: BTreeSet<u64> = artifact
            .source()
            .segments()
            .iter()
            .flat_map(|seg| {
                let ps = self.memory.page_size();
                let first = seg.start() & !(ps - 1);
                let last = (seg.end().saturating_sub(1)) & !(ps - 1);
                (first..=last).step_by(ps as usize)
            })
            .collect();
        for page in pages {
            self.memory
                .watch_code_page(page)
                .map_err(|err| CaseOutcome::Fail {
                    category: FailureCategory::SmcError,
                    detail: err.to_string(),
                })?;
        }
        self.publish_artifact(&artifact)
    }

    fn compile_single_step(
        &mut self,
        pc: u64,
        isa: Isa,
        target: Target,
        tso_unaligned_pcs: &BTreeSet<u64>,
    ) -> Result<Arc<Executable>, CaseOutcome> {
        let tso = (!tso_unaligned_pcs.is_empty()).then_some(tso_unaligned_pcs);
        let single = self.decode_single_block(pc, isa)?;
        let artifact =
            Compiler::compile_block_tso(single, target, tso).map_err(|err| match err {
                CompileError::Unsupported(reason) => CaseOutcome::Fail {
                    category: FailureCategory::CompileUnsupported,
                    detail: format!("pc={pc:#x}: {reason}"),
                },
                other => CaseOutcome::Fail {
                    category: FailureCategory::CompileError,
                    detail: format!("pc={pc:#x}: {other}"),
                },
            })?;
        self.publish_artifact(&artifact)
    }

    fn scan_block(&self, pc: u64, isa: Isa) -> Result<Block, CaseOutcome> {
        let bytes = self.memory.read_mapped_prefix(pc, MAX_SOURCE_BYTES);
        if bytes.is_empty() {
            return Err(CaseOutcome::Fail {
                category: FailureCategory::FetchUnmapped,
                detail: format!("unmapped code at pc={pc:#x}"),
            });
        }
        let source = Source::new(isa, pc, bytes).map_err(|err| CaseOutcome::Fail {
            category: FailureCategory::SourceError,
            detail: format!("pc={pc:#x}: {err}"),
        })?;
        match Block::scan(pc, source.clone(), self.target.guest_a64()) {
            Ok(Scan::Complete(block)) => Ok(block),
            Ok(Scan::More { .. }) => Block::partial(pc, source, self.target.guest_a64())
                .map_err(|err| decode_error_outcome(pc, err)),
            Err(err) => Err(decode_error_outcome(pc, err)),
        }
    }

    fn decode_single_block(&self, pc: u64, isa: Isa) -> Result<Block, CaseOutcome> {
        let bytes = self.memory.read_mapped_prefix(pc, 15);
        if bytes.is_empty() {
            return Err(CaseOutcome::Fail {
                category: FailureCategory::FetchUnmapped,
                detail: format!("unmapped code at pc={pc:#x}"),
            });
        }
        let insn = shim::frontend::decode(isa, &bytes, pc, self.target.guest_a64())
            .map_err(|err| decode_error_outcome(pc, err))?;
        let source = Source::new(isa, pc, &bytes[..usize::from(insn.length)]).map_err(|err| {
            CaseOutcome::Fail {
                category: FailureCategory::SourceError,
                detail: format!("pc={pc:#x}: {err}"),
            }
        })?;
        Block::linear(source, self.target.guest_a64()).map_err(|err| decode_error_outcome(pc, err))
    }

    fn publish_artifact(&mut self, artifact: &Artifact) -> Result<Arc<Executable>, CaseOutcome> {
        if self.arena.remaining() < artifact.code().len().next_multiple_of(64) + 256 {
            self.arena = Arena::new(ARENA_BYTES).map_err(|err| CaseOutcome::Fail {
                category: FailureCategory::ArenaError,
                detail: err.to_string(),
            })?;
        }
        self.arena
            .publish(artifact)
            .map_err(|err| CaseOutcome::Fail {
                category: FailureCategory::ArenaError,
                detail: err.to_string(),
            })
    }
}

fn decode_error_outcome(pc: u64, err: DecodeError) -> CaseOutcome {
    match err {
        DecodeError::Unsupported { detail, .. } => CaseOutcome::Fail {
            category: FailureCategory::DecodeUnsupported,
            detail: format!("pc={pc:#x}: {detail}"),
        },
        other => CaseOutcome::Fail {
            category: FailureCategory::DecodeInvalid,
            detail: format!("pc={pc:#x}: {other}"),
        },
    }
}

fn verify_registers(case: &TestCase, frame: &Frame) -> CaseOutcome {
    let mut diffs = Vec::new();
    for (reg, expected) in &case.reg_data {
        let actual = read_fex_register(frame, reg, expected.len());
        for (lane, (&got, &want)) in actual.iter().zip(expected).enumerate() {
            if got != want {
                diffs.push(format!("{reg}[{lane}]: got={got:#018x} want={want:#018x}"));
            }
        }
    }
    if diffs.is_empty() {
        CaseOutcome::Pass
    } else {
        CaseOutcome::Fail {
            category: FailureCategory::Mismatch,
            detail: diffs.join("; "),
        }
    }
}

fn read_fex_register(frame: &Frame, reg: &str, count: usize) -> Vec<u64> {
    if let Some(gpr_idx) = gpr_index(reg) {
        return vec![frame.gpr[gpr_idx]];
    }
    if reg == "RIP" {
        return vec![frame.pc];
    }
    if reg == "FS" {
        return vec![frame.tls[2]];
    }
    if reg == "GS" {
        return vec![frame.tls[3]];
    }
    if let Some(rest) = reg.strip_prefix("XMM")
        && let Ok(idx) = rest.parse::<usize>()
        && idx < 16
    {
        let lo = &frame.q[idx];
        let hi = &frame.q[16 + idx];
        let lanes = [
            u64::from_le_bytes(lo[0..8].try_into().expect("8B")),
            u64::from_le_bytes(lo[8..16].try_into().expect("8B")),
            u64::from_le_bytes(hi[0..8].try_into().expect("8B")),
            u64::from_le_bytes(hi[8..16].try_into().expect("8B")),
        ];
        return lanes[..count.min(4)].to_vec();
    }
    if let Some(rest) = reg.strip_prefix("MM")
        && let Ok(idx) = rest.parse::<usize>()
        && idx < 8
    {
        let slot = &frame.x87[idx];
        let lanes = [
            u64::from_le_bytes(slot[0..8].try_into().expect("8B")),
            u64::from_le_bytes(slot[8..16].try_into().expect("8B")),
        ];
        return lanes[..count.min(2)].to_vec();
    }
    panic!("unsupported FEX RegData register '{reg}'");
}

fn gpr_index(reg: &str) -> Option<usize> {
    // shim 采用 x86 硬件编码序：RAX=0, RCX=1, RDX=2, RBX=3, RSP=4, RBP=5, RSI=6, RDI=7, R8..R15=8..15。
    Some(match reg {
        "RAX" => 0,
        "RCX" => 1,
        "RDX" => 2,
        "RBX" => 3,
        "RSP" => 4,
        "RBP" => 5,
        "RSI" => 6,
        "RDI" => 7,
        "R8" => 8,
        "R9" => 9,
        "R10" => 10,
        "R11" => 11,
        "R12" => 12,
        "R13" => 13,
        "R14" => 14,
        "R15" => 15,
        _ => return None,
    })
}
