//! 编译器、IR、块扫描、分支范围、PSTATE/DIT 恢复与执行状态契约集成测试。

#[path = "support/registers.rs"]
mod registers;

mod compiler_ir {
    mod block;
    mod branch_range;
    mod cache_exit;
    mod compiler;
    mod dit_recovery;
    mod execution_state;
    mod memory;
    mod memory_abort;
    mod pair_emission;
    mod pstate;
    mod source;
    mod target;
}
