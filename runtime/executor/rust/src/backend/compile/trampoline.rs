//! x64 14 字节快进跳板识别与运行时位图守卫发射：
//! 当 16 字节对齐入口精确匹配
//! `mov rax, rsp; mov [rax+0x20], rbx; push rbp; pop rbp; jmp rel32`（14 字节）
//! 且目标地址规范时，在入口前发射 2 指令 `native_code_bitmap` 非零快速检查与离线查表桩：
//! - `native_code_bitmap == 0` 或目标页未置位：直落执行原 4 条序言指令与 `jmp rel32`；
//! - `native_code_bitmap != 0` 且目标页置位：跳过 4 条序言指令（不改写 `[rsp+0x20]`、`rax`
//!   与 `[rsp-8]`）直达 `ExecutionExit::NativeTarget(target)`；
//! - 全部 14 字节保留在 `Source` 源码段并受写监视，任意字节热补丁均自动失效重编；
//! - 目标与入口地址均经 `guest_constant` 发射，保持 `SHC3` 跨进程通用与页对齐重定位安全。

use super::*;
use crate::target::X64AddressWidth;
use dynasm::dynasm;
use dynasmrt::{DynamicLabel, DynasmApi, DynasmLabelApi};

pub(crate) const X64_FAST_FORWARD_LEN: usize = 14;
const X64_FAST_FORWARD_PREFIX: [u8; 10] = [
    0x48, 0x8b, 0xc4, // mov rax, rsp
    0x48, 0x89, 0x58, 0x20, // mov qword ptr [rax + 0x20], rbx
    0x55, // push rbp
    0x5d, // pop rbp
    0xe9, // jmp rel32
];

/// 产物末尾待发射的 14 字节快进跳板位图查验桩。
pub(in crate::backend) struct NativeTrampoline {
    stub: DynamicLabel,
    miss: DynamicLabel,
    point: ActivePoint,
    entry_pc: u64,
    target_pc: u64,
}

/// 若 16 字节对齐入口 `pc` 处的前 14 字节精确匹配快进跳板且相对跳转目标规范，返回该目标 PC。
pub(crate) fn x64_fast_forward_target(
    pc: u64,
    bytes: &[u8],
    width: Option<X64AddressWidth>,
) -> Option<u64> {
    if pc & 0xf != 0 || bytes.len() < X64_FAST_FORWARD_LEN {
        return None;
    }
    if bytes[..X64_FAST_FORWARD_PREFIX.len()] != X64_FAST_FORWARD_PREFIX {
        return None;
    }
    let rel32 = i32::from_le_bytes(
        bytes[X64_FAST_FORWARD_PREFIX.len()..X64_FAST_FORWARD_LEN]
            .try_into()
            .expect("four rel32 bytes"),
    );
    let target = pc
        .wrapping_add(X64_FAST_FORWARD_LEN as u64)
        .wrapping_add_signed(i64::from(rel32));
    width
        .is_none_or(|width| width.is_canonical(target))
        .then_some(target)
}

impl Compiler {
    /// 扫描已译码指令流中全部完整的 14 字节快进跳板，返回按指令下标升序排列的 `(position, target_pc)`。
    /// 要求全部 5 条指令均已纳入本次 `Block`（保证 `Source` 段完整覆盖全部 14 字节供写监视与校验）。
    pub(super) fn x64_fast_forwards(
        source: &Source,
        instructions: &[Instruction],
        width: Option<X64AddressWidth>,
    ) -> Vec<(usize, u64)> {
        if source.isa() != Isa::X64 || instructions.len() < 5 {
            return Vec::new();
        }
        const EXPECTED_OFFSETS: [(u64, u8); 5] = [(0, 3), (3, 4), (7, 1), (8, 1), (9, 5)];
        let mut found = Vec::new();
        for position in 0..=instructions.len() - 5 {
            let entry = &instructions[position];
            if entry.pc & 0xf != 0 || entry.length != 3 {
                continue;
            }
            let contiguous = instructions[position..position + 5]
                .iter()
                .zip(EXPECTED_OFFSETS)
                .all(|(insn, (offset, len))| {
                    insn.pc == entry.pc.wrapping_add(offset) && insn.length == len
                });
            if !contiguous {
                continue;
            }
            let Some(bytes) = source.bytes_at(entry.pc) else {
                continue;
            };
            if let Some(target_pc) = x64_fast_forward_target(entry.pc, bytes, width) {
                found.push((position, target_pc));
            }
        }
        found
    }

    /// 发射 2 指令内联守卫：仅当 `Frame.native_code_bitmap != 0` 时转离线桩查验目标页位图；
    /// 未启用位图或目标页未置位时直落原 4 条序言指令（`miss` 处重置 `known_flags` 避免沿用被
    /// 查表改写的 NZCV）。
    pub(super) fn emit_x64_fast_forward_guard(&mut self, entry_pc: u64, target_pc: u64) {
        let point = self.active_point();
        let stub = self.code.new_dynamic_label();
        let miss = self.code.new_dynamic_label();
        self.load64(16, Frame::NATIVE_CODE_BITMAP);
        self.conditional_branch(
            control::range::ConditionalBranch::Zero {
                register: 16,
                wide: true,
                nonzero: true,
            },
            stub,
        );
        self.code.dynamic_label(miss);
        self.known_flags = None;
        self.native_trampolines.push(NativeTrampoline {
            stub,
            miss,
            point,
            entry_pc,
            target_pc,
        });
    }

    /// 产物末尾发射全部快进跳板离线查表桩：经 `guest_constant` 装载可重定位的目标与入口 PC，
    /// 携带产物内未命中续点 `x24` 进入 `INTERWORK_NATIVE_TRAMPOLINE`。
    pub(super) fn finish_native_trampolines(&mut self) {
        for trampoline in std::mem::take(&mut self.native_trampolines) {
            self.restore_point(trampoline.point);
            self.code.dynamic_label(trampoline.stub);
            self.guest_constant(23, trampoline.target_pc);
            self.guest_constant(25, trampoline.entry_pc);
            let miss = trampoline.miss;
            let interwork = Frame::INTERWORK;
            let offset = Frame::INTERWORK_NATIVE_TRAMPOLINE;
            dynasm!(self.code; .arch aarch64
                ; adr x24, =>miss
                ; ldr x17, [x28, interwork]
                ; add x17, x17, offset
                ; br x17
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::A64Features;

    fn x64_target() -> Target {
        let features = A64Features::new(false, false);
        Target::new(features, features)
            .unwrap()
            .with_x64_address_width(X64AddressWidth::Bits48)
    }

    fn make_ff_bytes(entry_pc: u64, target_pc: u64) -> [u8; X64_FAST_FORWARD_LEN] {
        let rel = i32::try_from(
            i128::from(target_pc) - i128::from(entry_pc + X64_FAST_FORWARD_LEN as u64),
        )
        .expect("rel32 in range");
        let mut bytes = [0u8; X64_FAST_FORWARD_LEN];
        bytes[..10].copy_from_slice(&X64_FAST_FORWARD_PREFIX);
        bytes[10..14].copy_from_slice(&rel.to_le_bytes());
        bytes
    }

    fn has_native_bitmap_guard(artifact: &Artifact) -> bool {
        let word = 0xf940_0390 | ((Frame::NATIVE_CODE_BITMAP / 8) << 10);
        artifact
            .code()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|bytes| u32::from_le_bytes(*bytes) == word)
    }

    #[test]
    fn fast_forward_recognition_enforces_alignment_bytes_and_canonical_target() {
        let entry = 0x1_0000u64;
        let target = 0x2_0000u64;
        let bytes = make_ff_bytes(entry, target);
        assert_eq!(
            x64_fast_forward_target(entry, &bytes, Some(X64AddressWidth::Bits48)),
            Some(target)
        );
        // 非 16 字节对齐入口不得折叠。
        assert_eq!(
            x64_fast_forward_target(entry + 8, &bytes, Some(X64AddressWidth::Bits48)),
            None
        );
        // 修改前 10 字节中任意一字节（如热补丁）均不得匹配。
        for index in 0..10 {
            let mut patched = bytes;
            patched[index] ^= 1;
            assert_eq!(
                x64_fast_forward_target(entry, &patched, Some(X64AddressWidth::Bits48)),
                None,
                "patched byte {index} must break fast-forward match"
            );
        }
        // 非规范目标地址不得折叠（交原 jmp 触发 #GP）。
        let non_canonical_entry = 0x0000_7fff_ffff_f000u64;
        let mut bad_rel = bytes;
        bad_rel[10..14].copy_from_slice(&0x2000i32.to_le_bytes());
        assert_eq!(
            x64_fast_forward_target(non_canonical_entry, &bad_rel, Some(X64AddressWidth::Bits48)),
            None
        );
    }

    #[test]
    fn fast_forward_artifact_emits_guard_covers_14_bytes_and_rebases_in_shc3() {
        let entry = 0x1_0000u64;
        let target = 0x3_4560u64;
        let bytes = make_ff_bytes(entry, target);
        let artifact = Compiler::compile(
            Source::new(Isa::X64, entry, bytes.to_vec()).unwrap(),
            x64_target(),
        )
        .unwrap();
        assert!(
            has_native_bitmap_guard(&artifact),
            "16B-aligned 14B fast-forward must emit native_code_bitmap guard"
        );
        // 全部 14 字节保留在 Source 段以接受写监视与热补丁失效。
        assert_eq!(artifact.source().segments().len(), 1);
        assert_eq!(artifact.source().segments()[0].start(), entry);
        assert_eq!(artifact.source().segments()[0].bytes(), &bytes);
        assert_eq!(artifact.instruction_count(), 5);

        // 非 16 字节对齐入口编译产物不含快进守卫。
        let unaligned_entry = entry + 4;
        let unaligned_bytes = make_ff_bytes(unaligned_entry, target);
        let unaligned = Compiler::compile(
            Source::new(Isa::X64, unaligned_entry, unaligned_bytes.to_vec()).unwrap(),
            x64_target(),
        )
        .unwrap();
        assert!(
            !has_native_bitmap_guard(&unaligned),
            "unaligned entry must not emit fast-forward guard"
        );

        // SHC3 打包与跨页重定位：目标与入口地址随 4 KiB 对齐平移精确更新。
        let recovery = artifact.encode_recovery().unwrap();
        let package = crate::backend::artifact::CachedPackage::from_compiled(artifact, recovery)
            .expect("fast-forward artifact must remain SHC3 cacheable");
        let rebased_entry = 0x5_0000u64;
        let rebased_target = target + (rebased_entry - entry);
        let rebased_source = Source::new(
            Isa::X64,
            rebased_entry,
            make_ff_bytes(rebased_entry, rebased_target).to_vec(),
        )
        .unwrap();
        #[cfg(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        ))]
        {
            let direct = Compiler::compile(rebased_source.clone(), x64_target()).unwrap();
            let materialized = package
                .materialize(rebased_entry, rebased_source, Vec::new(), x64_target())
                .expect("fast-forward SHC3 package must rebase cleanly");
            assert_eq!(materialized.code, direct.code());
        }
        #[cfg(not(all(
            target_arch = "aarch64",
            any(target_os = "android", target_os = "linux")
        )))]
        {
            let direct = Compiler::compile(rebased_source, x64_target()).unwrap();
            let encoded = package.to_bytes().unwrap();
            assert!(!encoded.is_empty());
            assert_eq!(direct.instruction_count(), 5);
        }
    }
}
