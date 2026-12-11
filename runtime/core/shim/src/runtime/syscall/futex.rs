use crate::runtime::{RunControl, futex};
use std::{io, sync::atomic::AtomicU32};

pub(super) fn wait(state: &AtomicU32, expected: u32) -> io::Result<()> {
    futex::wait_raw(state, expected, futex::Scope::Shared)
}

pub(super) fn wake(state: &AtomicU32) -> io::Result<usize> {
    futex::wake(state, 1, futex::Scope::Shared)
}

pub(super) fn wake_if(
    state: &AtomicU32,
    control: &RunControl,
    delivered: u32,
) -> io::Result<usize> {
    futex::cmp_requeue_shared(state, 1, 0, control.word(), delivered)
}
