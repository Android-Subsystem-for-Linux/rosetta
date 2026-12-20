//! 编码及恢复点检查；真实 EL0 权限、异常与维护效果由页对齐设备探针验证。

use shim::{
    backend::Compiler,
    frontend::{self, DecodeError},
    ir::{CacheOp, ExitKind, Operation, Register, Value},
    recovery::Pc,
    source::{Isa, Source},
    target::{A64Features, Target},
};

const PC: u64 = 0x1000;
const CACHE: [(u32, CacheOp); 5] = [
    (0xd50b_7b20, CacheOp::CleanToPou),
    (0xd50b_7a20, CacheOp::CleanToPoc),
    (0xd50b_7e20, CacheOp::CleanInvalidateToPoc),
    (0xd50b_7420, CacheOp::Zero),
    (0xd50b_7520, CacheOp::InvalidateInstruction),
];

#[test]
fn cache_operands_are_gprs_or_xzr_and_only_actual_access_is_marked_memory() {
    let features = A64Features::new(false, false);
    let target = Target::new(features, features).unwrap();
    for (base, kind) in CACHE {
        for rt in 0..32u8 {
            let word = base | u32::from(rt);
            let bytes = word.to_le_bytes();
            let address = if rt == 31 {
                Register::Zero
            } else {
                Register::Gpr(rt)
            };
            assert_eq!(
                frontend::a64::decode(&bytes, PC, features)
                    .unwrap()
                    .operation,
                Operation::Cache { kind, address },
            );
            let artifact =
                Compiler::compile(Source::new(Isa::A64, PC, bytes.as_slice()).unwrap(), target)
                    .unwrap();
            let accesses: Vec<_> = artifact
                .state_points()
                .iter()
                .filter(|point| point.memory)
                .collect();
            assert_eq!(accesses.len(), 1, "{word:08x}");
            let access = accesses[0];
            let start = if [16, 17, 18, 27, 28].contains(&rt) {
                8
            } else {
                4
            };
            assert_eq!(
                (access.start, access.end, access.pc),
                (start, start + 4, Pc::Guest(PC))
            );
            let native = u32::from_le_bytes(
                artifact.code()[start as usize..start as usize + 4]
                    .try_into()
                    .unwrap(),
            );
            assert_eq!(native, base | 16, "{word:08x}");
            let after = artifact
                .state_points()
                .iter()
                .find(|point| point.start == access.end)
                .unwrap();
            assert_eq!(
                after.pc,
                if kind == CacheOp::InvalidateInstruction {
                    Pc::Guest(PC)
                } else {
                    Pc::TargetConstant(PC + 4)
                }
            );
            assert!(!after.memory);
        }
    }
}

#[test]
fn privileged_ic_all_is_a_guest_undefined_instruction() {
    for base in [0xd508_7500u32, 0xd508_7100] {
        for rt in 0..32 {
            let word = base | rt;
            assert_eq!(
                frontend::a64::decode(&word.to_le_bytes(), PC, A64Features::new(false, false))
                    .unwrap()
                    .operation,
                Operation::Exit {
                    kind: ExitKind::UndefinedInstruction,
                    target: Value::Immediate(PC),
                    condition: None
                },
            );
        }
    }
}

#[test]
fn only_explicit_read_only_cache_geometry_registers_are_enabled() {
    for base in [0xd53b_0020u32, 0xd53b_00e0] {
        for rt in 0..32 {
            let word = base | rt;
            let register = if rt == 31 {
                Register::Zero
            } else {
                Register::Gpr(rt as u8)
            };
            assert_eq!(
                frontend::a64::decode(&word.to_le_bytes(), PC, A64Features::new(false, false))
                    .unwrap()
                    .operation,
                Operation::A64 {
                    word,
                    registers: [Some(register), None, None, None],
                    reads: 0,
                    writes: 1
                },
            );
        }
    }
    // CTR/DCZID 写入、SCTLR_EL1 读取及 DC IVAC 均不获得普通 SYS 直通。
    for word in [0xd51b_0020u32, 0xd51b_00e0, 0xd538_1000, 0xd508_7620] {
        assert!(matches!(
            frontend::a64::decode(&word.to_le_bytes(), PC, A64Features::new(false, false)),
            Err(DecodeError::Unsupported { .. } | DecodeError::Invalid { .. })
        ));
    }
}
