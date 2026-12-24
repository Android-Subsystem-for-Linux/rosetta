//! A64 前端译码、系统/原子/访存族与发射集成测试。

mod a64_frontend {
    mod atomic;
    mod barrier;
    mod cache;
    mod counter;
    mod dit_decode;
    mod exclusive;
    mod memory_families;
    mod rmw;
    mod structure;
    mod system;
}
