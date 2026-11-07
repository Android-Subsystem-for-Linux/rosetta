// Box64 bridge 的公开直接调用缓存。对 Box64 ARM64 dynarec 的 isSimpleWrapper 取 1 的
// wrapper，dynarec 在 bridge 处直接调用目标函数（call_n）；这里在 INT3 慢路径首次遇到
// bridge 时把“INT3 地址 → A64 目标、bridge 的 RET”登记给 shim，之后 shim 直接调用。
// shim 只认登记的条目，不解析 bridge 的私有布局。
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include "bridge.h"
#include "tools/bridge_private.h"
#include "debug.h"
#include "env.h"
#include "wrapper.h"
#include "xta64_wrappers.h"
#include "runtime.h"

ExecutionBridgeCache xta64_bridge_cache;

// 本构建不定义 ARM64，Box64 自身的 isSimpleWrapper 恒为 0；清单由 ARM64 的定义生成。
// 不能登记的 bridge 每次调用都经 INT3 慢路径来到这里，清单有两千多项，按地址排序后
// 二分查找，不逐项比较。
static wrapper_t simple_wrappers[] = {
#define XTA64_SIMPLE(name) &name,
    XTA64_SIMPLE_WRAPPERS(XTA64_SIMPLE)
#undef XTA64_SIMPLE
};
static pthread_once_t simple_wrappers_sorted = PTHREAD_ONCE_INIT;

static int compare_wrappers(const void* left, const void* right)
{
    uintptr_t a = (uintptr_t)*(const wrapper_t*)left;
    uintptr_t b = (uintptr_t)*(const wrapper_t*)right;
    return (a > b) - (a < b);
}

static void sort_simple_wrappers(void)
{
    qsort(simple_wrappers, sizeof(simple_wrappers) / sizeof(*simple_wrappers),
          sizeof(*simple_wrappers), compare_wrappers);
}

static int simple_wrapper(wrapper_t wrapper)
{
    pthread_once(&simple_wrappers_sorted, sort_simple_wrappers);
    return bsearch(&wrapper, simple_wrappers, sizeof(simple_wrappers) / sizeof(*simple_wrappers),
                   sizeof(*simple_wrappers), compare_wrappers)
           != NULL;
}

// R_RIP 已越过 INT3。与 Box64 dynarec 选择 call_n 的条件相同，调用日志打开时不登记，
// 保留 x64Int3 的追踪。
void xta64_note_bridge(x64emu_t* emu)
{
    uintptr_t pc = R_RIP - 1;
    // onebridge_t 按自身大小对齐，因而字段不跨页；未对齐的是普通 INT3。
    if (pc & (sizeof(onebridge_t) - 1))
        return;
    const onebridge_t* bridge = (const onebridge_t*)pc;
    if (!IsBridgeSignature(bridge->S, bridge->C) || bridge->C3 != 0xc3 || !bridge->w
        || BOX64ENV(log) >= LOG_DEBUG || BOX64ENV(rolling_log) || !simple_wrapper(bridge->w))
        return;
    size_t index = (pc >> 2) & (EXECUTION_BRIDGE_SLOTS - 1);
    for (size_t probe = 0; probe < EXECUTION_BRIDGE_PROBES; ++probe) {
        ExecutionBridge* slot = &xta64_bridge_cache.slots[index];
        uint64_t key = __atomic_load_n(&slot->pc, __ATOMIC_ACQUIRE);
        if (key == pc)
            return;
        // 先以不可能的 pc 占槽，再写目标并以 release 发布。
        uint64_t empty = 0;
        if (!key && __atomic_compare_exchange_n(&slot->pc, &empty, UINT64_MAX, 0, __ATOMIC_ACQUIRE,
                                                __ATOMIC_RELAXED)) {
            slot->target = (uintptr_t)bridge->f;
            slot->continuation = (uintptr_t)&bridge->C3;
            __atomic_store_n(&slot->pc, pc, __ATOMIC_RELEASE);
            return;
        }
        index = (index + 1) & (EXECUTION_BRIDGE_SLOTS - 1);
    }
}

void xta64_free_bridge(bridge_t** bridge);

// 卸载库时其 bridge 地址可能被复用；调用方保证不再使用待释放的函数，清空后不会命中旧目标。
void FreeBridge(bridge_t** bridge)
{
    for (size_t index = 0; index < EXECUTION_BRIDGE_SLOTS; ++index)
        __atomic_store_n(&xta64_bridge_cache.slots[index].pc, 0, __ATOMIC_RELEASE);
    xta64_free_bridge(bridge);
}
