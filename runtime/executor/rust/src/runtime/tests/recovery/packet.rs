use super::*;

pub(super) fn frame_words(frame: &Frame) -> [u64; 104] {
    let mut words = [0; 104];
    words[..31].copy_from_slice(&frame.gpr);
    words[31] = frame.sp;
    words[32] = frame.pc;
    words[33] = frame.flags;
    words[34..38].copy_from_slice(&frame.tls);
    for (i, q) in frame.q.iter().enumerate() {
        words[38 + i * 2] = u64::from_ne_bytes(q[..8].try_into().unwrap());
        words[39 + i * 2] = u64::from_ne_bytes(q[8..].try_into().unwrap());
    }
    words[102] = frame.fpcr;
    words[103] = frame.fpsr;
    words
}

pub(super) fn native_words(state: &NativeState) -> [u64; 100] {
    let mut words = [0; 100];
    words[..31].copy_from_slice(&state.gpr);
    words[31] = state.sp;
    words[32] = state.pc;
    words[33] = state.flags;
    for (i, q) in state.q.iter().enumerate() {
        words[34 + i * 2] = u64::from_ne_bytes(q[..8].try_into().unwrap());
        words[35 + i * 2] = u64::from_ne_bytes(q[8..].try_into().unwrap());
    }
    words[98] = state.fpcr;
    words[99] = state.fpsr;
    words
}
