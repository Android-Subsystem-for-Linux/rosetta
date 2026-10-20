//! 每个可达发射指令前插入真实 BRK，从内核 ucontext 恢复架构状态。
//! 每次捕获在独立子进程，不能把测试信号处置装进产品或其他测试线程。
use crate::runtime::*;
use crate::{
    backend::Compiler,
    recovery::NativeState,
    source::{Isa, Source},
};

mod arithmetic;
mod capture;
mod cases;
mod driver;
mod model;
mod packet;

use cases::{initial, source};
use model::expected;
use packet::{frame_words, native_words};

const BASE: u64 = 0x1234_5678_9000;
const MAGIC: u64 = 0x5348_494d_4650_5431;
const LOADED: u64 = 0xa5f0_abcd_9876_3210;
const CHANGED: u64 = 0xfedc_ba98_7654_32ef;
