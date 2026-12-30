//! x64 单字节 `INT3` 桥接调用冷路径（16 KiB 跨页、M2 Mixed 页、缺页或 DIT 回退）。
use super::Gate;
use crate::{
    source::Isa,
    state::{ExecutionBridgeRecord, Frame},
};
use asl_abi_shim::{
    EXECUTION_BRIDGE_PROBES, EXECUTION_BRIDGE_SLOTS, ExecutionBridge, ExecutionRegisters,
};
use std::io;
use zerocopy::IntoBytes;

impl Gate {
    /// 按与 `interwork.S` 相同的开放寻址与 seqlock 顺序经 `Gate::read` 查询桥接缓存，
    /// 透明兼容 16 KiB M2 Mixed 页与未驻留别名槽。
    ///
    /// # Safety
    /// 调用方保证当前线程已安装 runtime 信号处置并放行同步 SIGSEGV/SIGBUS，且 `window` 仍存活。
    unsafe fn lookup_bridge(
        window: (u64, u64, u64),
        cache: u64,
        int3_pc: u64,
    ) -> io::Result<Option<ExecutionBridge>> {
        let stride = size_of::<ExecutionBridge>() as u64;
        for probe in 0..EXECUTION_BRIDGE_PROBES as u64 {
            let index = ((int3_pc >> 2) + probe) & (EXECUTION_BRIDGE_SLOTS as u64 - 1);
            let Some(slot_addr) = cache.checked_add(index * stride) else {
                return Ok(None);
            };
            let Some(payload_addr) = slot_addr.checked_add(16) else {
                return Ok(None);
            };
            // 严格镜像 `interwork.S:236-247` 三步 seqlock：`head([pc, seq]) -> Acquire ->
            // payload([target, continuation]) -> Acquire -> verify([pc, seq])`，防止 ARM64
            // 将载荷加载重排到 `seq` 之前造成陈旧/撕裂目标。
            let mut head = [0u64; 2];
            // SAFETY: 调用方保证窗口与信号处置有效；`Self::read` 处理 16 KiB PTE 与故障。
            unsafe {
                Self::read(window, slot_addr, head.as_mut_bytes())?;
            }
            if head[0] == 0 {
                return Ok(None);
            }
            if head[0] != int3_pc {
                continue;
            }
            if (head[1] & 1) != 0 {
                return Ok(None);
            }
            std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
            let mut payload = [0u64; 2];
            // SAFETY: 同上；此时 `head` 已通过 Acquire 栅栏严格先于载荷读取。
            unsafe {
                Self::read(window, payload_addr, payload.as_mut_bytes())?;
            }
            std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
            let mut verify = [0u64; 2];
            // SAFETY: 同上；此时载荷读取已通过 Acquire 栅栏严格先于二次校验。
            unsafe {
                Self::read(window, slot_addr, verify.as_mut_bytes())?;
            }
            if verify == head {
                return Ok(Some(ExecutionBridge {
                    pc: head[0],
                    seq: head[1],
                    target: payload[0],
                    continuation: payload[1],
                }));
            }
            return Ok(None);
        }
        Ok(None)
    }

    /// x64 单字节 `INT3` 桥接调用冷路径：命中桥接缓存时在改写 `Frame` 前写好 96 B
    /// `ExecutionBridgeRecord` 头部与公开 `RSP`/`RBP`/`RIP`，再原子提交切入 A64 目标函数；
    /// 未命中返回 `Ok(false)` 交由调用方按 `ExecutionExit::Breakpoint` 交付。
    ///
    /// # Safety
    /// 与 [`Self::enter`] 相同。
    pub(in crate::runtime) unsafe fn bridge_call(frame: &mut Frame) -> io::Result<bool> {
        if frame.isa() != Isa::X64
            || frame.execution.state.registers == 0
            || frame.execution.bridge_cache == 0
        {
            return Ok(false);
        }
        let window = Self::window(frame);
        // SAFETY: 全部读取与写入都在改写 `frame` 之前完成，任意故障可无副作用重试。
        let Some(bridge) =
            (unsafe { Self::lookup_bridge(window, frame.execution.bridge_cache, frame.pc) })?
        else {
            return Ok(false);
        };
        let Some(sp_rec) = frame
            .execution
            .resume
            .sp
            .checked_sub(ExecutionBridgeRecord::SIZE as u64)
        else {
            return Ok(false);
        };
        let sp_rec = sp_rec & !15;
        let header: [u64; 12] = [
            bridge.continuation,
            frame.flags,
            Frame::fpcr_from_mxcsr(frame.mxcsr),
            frame.tls[2],
            frame.tls[3],
            frame.gpr[3],
            frame.gpr[4],
            frame.gpr[5],
            frame.gpr[12],
            frame.gpr[13],
            frame.gpr[14],
            frame.gpr[15],
        ];
        let rsp_rbp = [frame.gpr[4], frame.gpr[5]];
        let view_regs = frame.execution.state.registers;
        // SAFETY: 调用方保证窗口与信号处置有效；写故障保持 x64 现场完整供重试。
        unsafe {
            Self::write(window, sp_rec, header.as_bytes())?;
            Self::write(
                window,
                view_regs + core::mem::offset_of!(ExecutionRegisters, gpr) as u64 + 32,
                rsp_rbp.as_bytes(),
            )?;
            Self::write(
                window,
                view_regs + core::mem::offset_of!(ExecutionRegisters, pc) as u64,
                bridge.continuation.as_bytes(),
            )?;
        }
        let [rdi, rsi, rdx, rcx, r8, r9] = [
            frame.gpr[7],
            frame.gpr[6],
            frame.gpr[2],
            frame.gpr[1],
            frame.gpr[8],
            frame.gpr[9],
        ];
        frame.execution.stack_record = sp_rec;
        frame.isa = Frame::isa_index(Isa::A64) as u64;
        frame.pc = bridge.target;
        frame.sp = sp_rec;
        frame.fpcr = frame.execution.resume.fpcr;
        frame.flags = frame.execution.resume.flags;
        frame.gpr[0] = rdi;
        frame.gpr[1] = rsi;
        frame.gpr[2] = rdx;
        frame.gpr[3] = rcx;
        frame.gpr[4] = r8;
        frame.gpr[5] = r9;
        frame.gpr[18] = frame.execution.platform;
        frame.gpr[19..23].copy_from_slice(&frame.deferred);
        frame.gpr[29] = frame.execution.resume.sp;
        frame.gpr[30] = frame.execution.return_address;
        frame.deferred = [0; 4];
        Ok(true)
    }
}
