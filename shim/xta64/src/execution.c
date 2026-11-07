// 通过 /dev/shim 取得执行映像：Box64 已解析的 FASTNAN/FASTROUND 设置作为配置交给设备，
// 映像在进程地址空间存续期间有效，fork 的子进程继承同一映射。
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>
#include "debug.h"
#include "env.h"
#include "runtime.h"

static pthread_once_t execution_once = PTHREAD_ONCE_INIT;
static xta64_entry execution_entry;

static void execution_failed(const char* operation)
{
    printf_log(LOG_NONE, "xta64: %s: %s\n", operation, strerror(errno));
    abort();
}

static void prepare_execution(void)
{
    int device = open("/dev/shim", O_RDONLY | O_CLOEXEC);
    if (device < 0)
        execution_failed("open /dev/shim");
    // 取值与 Box64 dynarec 读取的同名设置相同。
    ExecutionConfig config = {
        .isa = EXECUTION_ISA_X64,
        .nan_mode = (uint16_t)BOX64ENV(dynarec_fastnan),
        .round_mode = (uint16_t)BOX64ENV(dynarec_fastround),
        .bridge_cache = (uintptr_t)&xta64_bridge_cache,
    };
    int image = ioctl(device, SHIM_PREPARE_EXECUTION, &config);
    if (image < 0)
        execution_failed("SHIM_PREPARE_EXECUTION");
    close(device);
    uint8_t* base = mmap(NULL, EXECUTION_IMAGE_SIZE, PROT_READ | PROT_EXEC, MAP_SHARED, image, 0);
    if (base == MAP_FAILED)
        execution_failed("mmap execution image");
    close(image);
    execution_entry = (xta64_entry)(base + EXECUTION_ENTER);
}

xta64_entry xta64_execution(void)
{
    pthread_once(&execution_once, prepare_execution);
    return execution_entry;
}
