//! near JMP 的完整目标、真实读取与精确控制转移；不写 guest 栈。
mod cases;
mod counter;
mod faults;
mod notification;
mod recovery;
mod values;

use super::x64_fixture::Fixture;
use super::*;
use cases::Case;

const PC: u64 = 0x2003;
const STACK: u64 = 0x8000;
const DESTINATION: u64 = 0x4567;
