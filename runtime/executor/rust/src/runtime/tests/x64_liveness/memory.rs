//! 内存 CMP/TEST 紧跟唯一的 Jcc：只经 NZCV 衔接，每个条件码的方向与 x86 定义一致；
//! 读取故障报告在比较处、延迟记录不变，任意原生字被打断后从比较重做。
use super::super::x64_fixture::Fixture;
use super::super::*;
use super::{CAPACITY, PC, STACK};

const SLOT: u64 = 0x110;
const ENTRY_CLEAR: u64 = 0x200;
/// CF、ZF、SF、OF 全部置位：从旧记录求值的分支方向至少有一半会错。
const ENTRY_SET: u64 = 0x200 | 0x1 | 0x40 | 0x80 | 0x800;

struct Compare {
    bytes: &'static [u8],
    bits: u32,
    memory_left: bool,
    subtract: bool,
    /// 立即数形式的另一个操作数；None 时取 RAX。
    immediate: Option<u64>,
}

const COMPARES: [Compare; 5] = [
    Compare {
        bytes: &[0x39, 0x43, 0x10], // cmp [rbx+0x10],eax
        bits: 32,
        memory_left: true,
        subtract: true,
        immediate: None,
    },
    Compare {
        bytes: &[0x48, 0x3b, 0x43, 0x10], // cmp rax,[rbx+0x10]
        bits: 64,
        memory_left: false,
        subtract: true,
        immediate: None,
    },
    Compare {
        bytes: &[0x66, 0x3b, 0x43, 0x10], // cmp ax,[rbx+0x10]
        bits: 16,
        memory_left: false,
        subtract: true,
        immediate: None,
    },
    Compare {
        bytes: &[0x80, 0x7b, 0x10, 0x80], // cmp byte [rbx+0x10],0x80
        bits: 8,
        memory_left: true,
        subtract: true,
        immediate: Some(0x80),
    },
    Compare {
        bytes: &[0xf6, 0x43, 0x10, 0x81], // test byte [rbx+0x10],0x81
        bits: 8,
        memory_left: true,
        subtract: false,
        immediate: Some(0x81),
    },
];

impl Compare {
    /// 比较后接 `jcc +5; mov edx,1; add rsi,rdi`：两条路径上标志都被 ADD 覆盖。
    fn program(&self, cc: u8) -> Vec<u8> {
        let mut bytes = self.bytes.to_vec();
        bytes.extend([0x70 | cc, 0x05]); // jcc over mov
        bytes.extend([0xba, 0x01, 0x00, 0x00, 0x00, 0x48, 0x01, 0xfe]); // mov edx,1; add rsi,rdi
        bytes
    }

    /// x86 对 `left - right`（TEST 为 `left & right`）在本宽度上的条件 cc 是否成立。
    fn taken(&self, cc: u8, memory: u64, rax: u64) -> bool {
        let mask = u64::MAX >> (64 - self.bits);
        let sign = 1u64 << (self.bits - 1);
        let other = self.immediate.unwrap_or(rax) & mask;
        let memory = memory & mask;
        let (a, b) = if self.memory_left {
            (memory, other)
        } else {
            (other, memory)
        };
        let result = if self.subtract {
            a.wrapping_sub(b) & mask
        } else {
            a & b
        };
        let carry = self.subtract && a < b;
        let overflow = self.subtract && (a ^ b) & (a ^ result) & sign != 0;
        let (zero, negative) = (result == 0, result & sign != 0);
        let condition = match cc >> 1 {
            0 => overflow,
            1 => carry,
            2 => zero,
            3 => carry || zero,
            4 => negative,
            6 => negative != overflow,
            7 => zero || negative != overflow,
            _ => unreachable!("parity conditions are not fused"),
        };
        condition != (cc & 1 != 0)
    }
}

fn prepare(fixture: &mut Fixture, state: &mut Frame, memory: u64, rax: u64, entry: u64) {
    fixture.write(SLOT, memory);
    state.gpr[0] = rax;
    state.gpr[3] = SLOT - 0x10;
    state.gpr[2] = 0;
    state.flags = entry;
}

#[test]
fn memory_compares_feeding_only_the_next_branch_take_every_condition() {
    let values = [
        (0, 0),
        (1, 2),
        (2, 1),
        (0x8000_0000_0000_0000, 1),
        (0x7fff_ffff_ffff_ffff, u64::MAX),
        (0xffff_ffff_ffff_ff80, 0x80),
        (0x1234_5678_9abc_7f7f, 0xdead_beef_0000_8080),
    ];
    for compare in &COMPARES {
        let bytes = compare.program(4);
        Fixture::every_word_resumes(CAPACITY, PC, STACK, &bytes, |fixture, state| {
            prepare(fixture, state, 0x7f, 0x80, ENTRY_SET);
        });
    }
    // 每个线程同一时刻只能有一个夹具：逐字中断用完各自的夹具后再建这一个。
    let mut fixture = Fixture::new(CAPACITY);
    for compare in &COMPARES {
        for (index, &(memory, rax)) in values.iter().enumerate() {
            let entry = if index % 2 == 0 {
                ENTRY_CLEAR
            } else {
                ENTRY_SET
            };
            for cc in (0..16).filter(|cc| !matches!(cc, 10 | 11)) {
                let code = fixture.code(PC, &compare.program(cc));
                let mut state = fixture.state(PC, STACK);
                prepare(&mut fixture, &mut state, memory, rax, entry);
                assert_eq!(
                    fixture.execute(&code, &mut state),
                    Stop::Boundary(ExitKind::Fallthrough)
                );
                assert_eq!(
                    state.gpr[2],
                    u64::from(!compare.taken(cc, memory, rax)),
                    "{:02x?} memory={memory:#x} rax={rax:#x} cc={cc}",
                    compare.bytes
                );
            }
        }
    }
}

#[test]
fn a_faulting_memory_compare_reports_the_compare_with_the_entry_flags() {
    let mut fixture = Fixture::new(CAPACITY);
    for compare in &COMPARES {
        let code = fixture.code(PC, &compare.program(4));
        let mut state = fixture.state(PC, STACK);
        prepare(&mut fixture, &mut state, 0, 0, ENTRY_SET);
        state.gpr[3] = 0x1_0000_0000;
        let Stop::Fault(fault) = fixture.execute(&code, &mut state) else {
            panic!(
                "{:02x?}: the load outside the window must fault",
                compare.bytes
            );
        };
        assert_eq!(fault.signal(), libc::SIGSEGV);
        assert_eq!((state.pc, state.gpr[2]), (PC, 0));
        state.materialize_flags().unwrap();
        assert_eq!(state.flags, ENTRY_SET, "{:02x?}", compare.bytes);
    }
}
