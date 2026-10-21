use super::*;

pub(super) struct Gate {
    pub state: u32,
    pub context_interrupt: u32,
    pub message: [u8; MSG_SIZE],
}

impl Gate {
    pub fn completed(peer: &Peer, frame: &Frame) {
        for (offset, expected) in [
            (
                THREAD_CONTEXT_STATE_OFFSET,
                SYSMSG__CONTEXT_STATE_SYSCALL_TRAP,
            ),
            (THREAD_CONTEXT_THREAD_ID_OFFSET, SYSTRAP_INVALID_THREAD_ID),
            (THREAD_CONTEXT_LAST_THREAD_ID_OFFSET, TID),
        ] {
            assert_eq!(peer.tc_word(CID, offset).load(Ordering::Acquire), expected);
        }
        assert_eq!(
            peer.read::<i64>(CID, THREAD_CONTEXT_SIGNO_OFFSET),
            i64::from(libc::SIGSYS)
        );
        assert_eq!(
            peer.read::<i32>(CID, THREAD_CONTEXT_SIGNAL_INFO__SIGNO_OFFSET),
            libc::SIGSYS
        );
        assert_eq!(
            peer.read::<u64>(CID, THREAD_CONTEXT_SIGNAL_INFO__FIELDS_OFFSET),
            frame.pc
        );
        assert_eq!(
            peer.read::<u32>(CID, THREAD_CONTEXT_SIGNAL_INFO__FIELDS_OFFSET + 8),
            frame.gpr[8] as u32
        );
    }

    pub fn capture(peer: &Peer) -> Self {
        let value = Self {
            state: peer.msg_word(TID, MSG_STATE_OFFSET).load(Ordering::Acquire),
            context_interrupt: peer
                .tc_word(CID, THREAD_CONTEXT_INTERRUPT_OFFSET)
                .load(Ordering::Acquire),
            message: peer.msg_bytes(Fixture::msg(TID)),
        };
        assert_eq!(value.state, SYSMSG__THREAD_STATE_PREP);
        assert_eq!(value.context_interrupt, 0);
        assert_eq!(
            peer.tc_word(CID, THREAD_CONTEXT_STATE_OFFSET)
                .load(Ordering::Acquire),
            SYSMSG__CONTEXT_STATE_NONE
        );
        assert_eq!(
            peer.tc_word(CID, THREAD_CONTEXT_THREAD_ID_OFFSET)
                .load(Ordering::Acquire),
            TID
        );
        value
    }

    pub fn hex(&self) -> String {
        self.message
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

// 只归测试的结果比较：Frame 内部宿主地址不是 Go payload 字段。
pub(super) fn visible_frame(frame: Frame) -> Frame {
    let mut visible = Frame::new(Isa::A64);
    visible.gpr = frame.gpr;
    visible.sp = frame.sp;
    visible.pc = frame.pc;
    visible.flags = frame.flags;
    visible.tls[0] = frame.tls[0];
    visible.q = frame.q;
    visible.fpcr = frame.fpcr;
    visible.fpsr = frame.fpsr;
    visible
}
