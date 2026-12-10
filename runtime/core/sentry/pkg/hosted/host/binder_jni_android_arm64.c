#if defined(__ANDROID__) && defined(__aarch64__)

#include <android/binder_ibinder.h>
#include <android/binder_ibinder_jni.h>
#include <android/binder_parcel.h>
#include <android/binder_status.h>
#include <jni.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define ROSETTA_EXECUTOR_DESCRIPTOR "com.github.rosetta.sys.core.IExecutor"
#define ROSETTA_TX_ATTACH (FIRST_CALL_TRANSACTION + 0)
#define ROSETTA_TX_CREATE_THREAD (FIRST_CALL_TRANSACTION + 1)
#define ROSETTA_TX_START_THREAD (FIRST_CALL_TRANSACTION + 2)

static pthread_once_t g_executor_class_once = PTHREAD_ONCE_INIT;
static AIBinder_Class* g_executor_class = NULL;

static void* rosetta_noop_create(void* args) {
    return args;
}

static void rosetta_noop_destroy(void* user_data) {
    (void)user_data;
}

static binder_status_t rosetta_noop_transact(
    AIBinder* binder, transaction_code_t code, const AParcel* in, AParcel* out) {
    (void)binder;
    (void)code;
    (void)in;
    (void)out;
    return STATUS_UNKNOWN_TRANSACTION;
}

static void rosetta_init_executor_class(void) {
    g_executor_class = AIBinder_Class_define(
        ROSETTA_EXECUTOR_DESCRIPTOR,
        rosetta_noop_create,
        rosetta_noop_destroy,
        rosetta_noop_transact);
}

static const AIBinder_Class* rosetta_executor_class(void) {
    pthread_once(&g_executor_class_once, rosetta_init_executor_class);
    return g_executor_class;
}

static void rosetta_set_err(char* err_buf, size_t err_cap, const char* msg) {
    if (err_buf == NULL || err_cap == 0) {
        return;
    }
    snprintf(err_buf, err_cap, "%s", msg ? msg : "unknown binder error");
}

static int rosetta_read_status(const AParcel* out, char* err_buf, size_t err_cap) {
    AStatus* status = NULL;
    binder_status_t rc = AParcel_readStatusHeader(out, &status);
    if (rc != STATUS_OK) {
        if (status != NULL) {
            AStatus_delete(status);
        }
        if (err_buf != NULL && err_cap > 0) {
            snprintf(err_buf, err_cap, "AParcel_readStatusHeader failed: %d", (int)rc);
        }
        return -1;
    }
    if (AStatus_isOk(status)) {
        AStatus_delete(status);
        return 0;
    }
    const char* msg = AStatus_getMessage(status);
    binder_exception_t exc = AStatus_getExceptionCode(status);
    binder_status_t st = AStatus_getStatus(status);
    if (err_buf != NULL && err_cap > 0) {
        if (msg != NULL && msg[0] != '\0') {
            snprintf(err_buf, err_cap, "%s", msg);
        } else {
            snprintf(err_buf, err_cap, "binder exception=%d status=%d", (int)exc, (int)st);
        }
    }
    AStatus_delete(status);
    return -1;
}

typedef struct {
    uint8_t* data;
    int32_t len;
} rosetta_byte_buf_t;

static bool rosetta_byte_allocator(void* array_data, int32_t length, int8_t** out_buffer) {
    rosetta_byte_buf_t* buf = (rosetta_byte_buf_t*)array_data;
    if (length < 0) {
        return false;
    }
    buf->len = length;
    if (length == 0) {
        buf->data = NULL;
        *out_buffer = NULL;
        return true;
    }
    uint8_t* mem = (uint8_t*)malloc((size_t)length);
    if (mem == NULL) {
        return false;
    }
    buf->data = mem;
    *out_buffer = (int8_t*)mem;
    return true;
}

JNIEXPORT jlong JNICALL
Java_com_github_rosetta_sys_core_ExecutorBinder_nativeAdopt(
    JNIEnv* env, jclass clazz, jobject binder) {
    (void)clazz;
    if (env == NULL || binder == NULL) {
        return 0;
    }
    AIBinder* native = AIBinder_fromJavaBinder(env, binder);
    return (jlong)(uintptr_t)native;
}

int rosetta_binder_associate(uintptr_t handle, char* err_buf, size_t err_cap) {
    AIBinder* binder = (AIBinder*)handle;
    if (binder == NULL) {
        rosetta_set_err(err_buf, err_cap, "null executor AIBinder");
        return -1;
    }
    const AIBinder_Class* clazz = rosetta_executor_class();
    if (clazz == NULL) {
        rosetta_set_err(err_buf, err_cap, "AIBinder_Class_define failed");
        return -1;
    }
    if (!AIBinder_associateClass(binder, clazz)) {
        rosetta_set_err(err_buf, err_cap, "AIBinder_associateClass mismatch for IExecutor");
        return -1;
    }
    return 0;
}

int rosetta_binder_attach(
    uintptr_t handle,
    const uint8_t* config,
    int32_t config_len,
    int memory_fd,
    int control_fd,
    int kill_fd,
    uint8_t** out_ready,
    int32_t* out_ready_len,
    char* err_buf,
    size_t err_cap) {
    AIBinder* binder = (AIBinder*)handle;
    *out_ready = NULL;
    *out_ready_len = 0;
    if (binder == NULL) {
        rosetta_set_err(err_buf, err_cap, "executor binder is closed");
        return -1;
    }
    AParcel* in = NULL;
    AParcel* out = NULL;
    binder_status_t rc = AIBinder_prepareTransaction(binder, &in);
    if (rc != STATUS_OK) {
        snprintf(err_buf, err_cap, "AIBinder_prepareTransaction failed: %d", (int)rc);
        return -1;
    }
    static const int8_t empty_byte = 0;
    const int8_t* cfg_ptr = (config != NULL && config_len > 0) ? (const int8_t*)config : &empty_byte;
    rc = AParcel_writeByteArray(in, cfg_ptr, config_len);
    if (rc == STATUS_OK) rc = AParcel_writeParcelFileDescriptor(in, memory_fd);
    if (rc == STATUS_OK) rc = AParcel_writeParcelFileDescriptor(in, control_fd);
    if (rc == STATUS_OK) rc = AParcel_writeParcelFileDescriptor(in, kill_fd);
    if (rc != STATUS_OK) {
        AParcel_delete(in);
        snprintf(err_buf, err_cap, "attach marshal failed: %d", (int)rc);
        return -1;
    }
    rc = AIBinder_transact(binder, ROSETTA_TX_ATTACH, &in, &out, 0);
    if (rc != STATUS_OK) {
        if (out != NULL) AParcel_delete(out);
        snprintf(err_buf, err_cap, "IExecutor.attach transact failed: %d", (int)rc);
        return -1;
    }
    if (rosetta_read_status(out, err_buf, err_cap) != 0) {
        AParcel_delete(out);
        return -1;
    }
    rosetta_byte_buf_t ready = {NULL, 0};
    rc = AParcel_readByteArray(out, &ready, rosetta_byte_allocator);
    AParcel_delete(out);
    if (rc != STATUS_OK) {
        free(ready.data);
        snprintf(err_buf, err_cap, "IExecutor.attach read ready failed: %d", (int)rc);
        return -1;
    }
    *out_ready = ready.data;
    *out_ready_len = ready.len;
    return 0;
}

int rosetta_binder_create_thread(
    uintptr_t handle,
    uint32_t sysmsg_id,
    int interrupt_fd,
    int32_t* out_tid,
    char* err_buf,
    size_t err_cap) {
    AIBinder* binder = (AIBinder*)handle;
    *out_tid = 0;
    if (binder == NULL) {
        rosetta_set_err(err_buf, err_cap, "executor binder is closed");
        return -1;
    }
    AParcel* in = NULL;
    AParcel* out = NULL;
    binder_status_t rc = AIBinder_prepareTransaction(binder, &in);
    if (rc != STATUS_OK) {
        snprintf(err_buf, err_cap, "AIBinder_prepareTransaction failed: %d", (int)rc);
        return -1;
    }
    rc = AParcel_writeUint32(in, sysmsg_id);
    if (rc == STATUS_OK) rc = AParcel_writeParcelFileDescriptor(in, interrupt_fd);
    if (rc != STATUS_OK) {
        AParcel_delete(in);
        snprintf(err_buf, err_cap, "createThread marshal failed: %d", (int)rc);
        return -1;
    }
    rc = AIBinder_transact(binder, ROSETTA_TX_CREATE_THREAD, &in, &out, 0);
    if (rc != STATUS_OK) {
        if (out != NULL) AParcel_delete(out);
        snprintf(err_buf, err_cap, "IExecutor.createThread transact failed: %d", (int)rc);
        return -1;
    }
    if (rosetta_read_status(out, err_buf, err_cap) != 0) {
        AParcel_delete(out);
        return -1;
    }
    int32_t tid = 0;
    rc = AParcel_readInt32(out, &tid);
    AParcel_delete(out);
    if (rc != STATUS_OK) {
        snprintf(err_buf, err_cap, "IExecutor.createThread read tid failed: %d", (int)rc);
        return -1;
    }
    *out_tid = tid;
    return 0;
}

int rosetta_binder_start_thread(
    uintptr_t handle,
    uint32_t sysmsg_id,
    char* err_buf,
    size_t err_cap) {
    AIBinder* binder = (AIBinder*)handle;
    if (binder == NULL) {
        rosetta_set_err(err_buf, err_cap, "executor binder is closed");
        return -1;
    }
    AParcel* in = NULL;
    AParcel* out = NULL;
    binder_status_t rc = AIBinder_prepareTransaction(binder, &in);
    if (rc != STATUS_OK) {
        snprintf(err_buf, err_cap, "AIBinder_prepareTransaction failed: %d", (int)rc);
        return -1;
    }
    rc = AParcel_writeUint32(in, sysmsg_id);
    if (rc != STATUS_OK) {
        AParcel_delete(in);
        snprintf(err_buf, err_cap, "startThread marshal failed: %d", (int)rc);
        return -1;
    }
    rc = AIBinder_transact(binder, ROSETTA_TX_START_THREAD, &in, &out, 0);
    if (rc != STATUS_OK) {
        if (out != NULL) AParcel_delete(out);
        snprintf(err_buf, err_cap, "IExecutor.startThread transact failed: %d", (int)rc);
        return -1;
    }
    int status_rc = rosetta_read_status(out, err_buf, err_cap);
    AParcel_delete(out);
    return status_rc;
}

void rosetta_binder_release(uintptr_t handle) {
    AIBinder* binder = (AIBinder*)handle;
    if (binder != NULL) {
        AIBinder_decStrong(binder);
    }
}

#endif
