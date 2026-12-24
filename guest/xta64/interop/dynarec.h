// 只对 Box64 的 dynarec/dynarec.c 强制包含：函数式宏改名 DynaCall 的定义，其他翻译
// 单元调用的 DynaCall 是 Rust 导出、优先经 /dev/xta64 EXECUTION_CALL 快切的反向回调入口。
#define DynaCall(...) xta64_dyna_call(__VA_ARGS__)
