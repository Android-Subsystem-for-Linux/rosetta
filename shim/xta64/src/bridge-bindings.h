// 只对 Box64 的 tools/bridge.c 强制包含：函数式宏改名 FreeBridge 的定义，其他翻译单元
// 调用的 FreeBridge 是 xta64 bridges.c 中先清空直接调用缓存的包装。
#define FreeBridge(...) xta64_free_bridge(__VA_ARGS__)
