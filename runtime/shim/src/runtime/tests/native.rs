//! 一次原生入场跨真实源码产物；跳转表只借用由夹具强持有的目标。
mod calls;
mod child;
mod control;
mod execution;
mod fixture;
mod flags;
mod misses;
mod owners;
mod plt;
mod publication;
mod recovery;
mod resident;

use super::*;
use crate::runtime::{JumpTables, files::Table, memory::AddressSpace};
use fixture::Fixture;
use std::os::fd::OwnedFd;

const PAGE: u64 = 4096;
const CAPACITY: usize = 32 * PAGE as usize;
const CALLER: u64 = 0x1000;
const CALLEE: u64 = 0x5200;
const REMOTE: u64 = 0x9400;
const LAST: u64 = 0xd600;
const SVC: u32 = 0xd400_0001;
const RET: u32 = 0xd65f_03c0;
