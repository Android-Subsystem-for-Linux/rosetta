//! 真正的只读请求页、独占地址空间和上游 futex 握手；隔离子进程设诊断期限。
mod failure;
mod fixture;
mod handshake;
mod lifecycle;
mod peer;
mod protection;
mod validation;

use crate::runtime::{RunControl, abi};
use fixture::Fixture;
use peer::Peer;
use std::{
    io,
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::Duration,
};

const PAGE: u64 = 4096;
const STUB: u64 = 1 << 47;
const SENTINEL: u64 = 0x73ca_14b9_8080_c6d2;
