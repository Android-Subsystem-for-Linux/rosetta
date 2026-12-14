//! 已暖原生目标仍服从真实映射权限。
mod permissions;

use super::*;

// 页内偏移使 target、caller 和返回入口分别占不同原生索引槽。
const CALLEE: u64 = SECOND + 0x200;

impl Fixture {
    fn native_program(&self) {
        let call = 0x9400_0000 | (((CALLEE - FIRST) / 4) as u32);
        self.memory.words(CODE_FILE, &[call, 0xd400_0001]);
        self.extra
            .words(CALLEE - SECOND, &[0x9100_2400, 0xd65f_03c0]); // ADD x0,#9; RET.
    }

    fn native_call(&self, input: &Frame, step: u64) {
        self.enqueue(input, false);
        assert_eq!(
            self.completed(Duration::from_secs(3)),
            DOORBELL_DONE_SYSCALL_DETACHED
        );
        let mut expected = input.clone();
        expected.gpr[0] += step;
        expected.gpr[30] = FIRST + 4;
        expected.pc = FIRST + 8;
        assert_eq!(self.read_frame(), expected);
    }

    fn native_fetch_fault(&self, input: &Frame, signal: i32, code: i32) {
        self.enqueue(input, false);
        assert_eq!(
            self.completed(Duration::from_secs(3)),
            DOORBELL_DONE_FAULT_DETACHED
        );
        let mut expected = input.clone();
        expected.gpr[30] = FIRST + 4;
        expected.pc = CALLEE;
        assert_eq!(self.read_frame(), expected);
        assert_eq!(
            self.tc_read::<i32>(CONTEXT_SLOT_SIGNAL_INFO_SIGNO_OFFSET),
            signal
        );
        assert_eq!(
            self.tc_read::<i32>(CONTEXT_SLOT_SIGNAL_INFO_CODE_OFFSET),
            code
        );
        assert_eq!(
            self.tc_read::<u64>(CONTEXT_SLOT_SIGNAL_INFO_FIELDS_OFFSET),
            CALLEE
        );
    }
}
