#define _COSMO_SOURCE
#include "npipe_win_nt.h"

#include <libc/dce.h>
#include <stddef.h>
#include <string.h>

#if defined(__x86_64__)
#include <libc/nt/dll.h>
#include <libc/nt/enum/fileflagandattributes.h>
#include <libc/nt/enum/wait.h>
#include <libc/nt/errors.h>
#include <libc/nt/events.h>
#include <libc/nt/files.h>
#include <libc/nt/ipc.h>
#include <libc/nt/memory.h>
#include <libc/nt/runtime.h>
#include <libc/nt/struct/overlapped.h>
#include <libc/nt/struct/securityattributes.h>
#include <libc/nt/synchronization.h>
#include <libc/nt/thread.h>
#endif

int devtools_nt_is_windows(void) {
  return IsWindows() ? 1 : 0;
}

#if defined(__x86_64__)

typedef bool32(__msabi* convert_sddl_fn)(const char16_t*, uint32_t, void**, uint32_t*);

uint32_t devtools_nt_overlapped_size(void) {
  return (uint32_t)sizeof(struct NtOverlapped);
}

int64_t devtools_nt_create_event_manual(void) {
  return CreateEvent(NULL, 1, 0, NULL);
}

void devtools_nt_set_event(int64_t event_handle) {
  if (event_handle != 0) {
    SetEvent(event_handle);
  }
}

void devtools_nt_close_handle(int64_t handle) {
  if (handle != 0 && handle != kNtInvalidHandleValue) {
    CloseHandle(handle);
  }
}

int64_t devtools_nt_create_named_pipe(const uint16_t* name_utf16, int first_instance,
                                      uint32_t buffer_size, uint32_t* out_err) {
  static convert_sddl_fn convert = NULL;
  if (convert == NULL) {
    int64_t advapi = LoadLibraryA("advapi32.dll");
    if (advapi == 0) {
      *out_err = GetLastError();
      return -1;
    }
    convert = (convert_sddl_fn)GetProcAddress(
        advapi, "ConvertStringSecurityDescriptorToSecurityDescriptorW");
    if (convert == NULL) {
      *out_err = GetLastError();
      return -1;
    }
  }
  static const char16_t kSddl[] = u"D:P(A;;GA;;;OW)";
  void* sd = NULL;
  if (!convert(kSddl, 1u, &sd, NULL) || sd == NULL) {
    *out_err = GetLastError();
    return -1;
  }

  struct NtSecurityAttributes sa;
  memset(&sa, 0, sizeof(sa));
  sa.nLength = (uint32_t)sizeof(sa);
  sa.lpSecurityDescriptor = (struct NtSecurityDescriptor*)sd;
  sa.bInheritHandle = 0;

  uint32_t open_mode = kNtPipeAccessDuplex | kNtFileFlagOverlapped;
  if (first_instance) {
    open_mode |= kNtFileFlagFirstPipeInstance;
  }
  uint32_t pipe_mode = kNtPipeTypeMessage | kNtPipeReadmodeMessage | kNtPipeRejectRemoteClients;
  int64_t h = CreateNamedPipe((const char16_t*)name_utf16, open_mode, pipe_mode,
                              kNtPipeUnlimitedInstances, buffer_size, buffer_size, 0, &sa);
  uint32_t err = GetLastError();
  LocalFree(sd);
  if (h == kNtInvalidHandleValue) {
    *out_err = err;
    return -1;
  }
  *out_err = 0;
  return h;
}

int devtools_nt_connect_named_pipe(int64_t pipe_handle, int64_t event_handle, void* overlapped,
                                   uint32_t* out_err) {
  struct NtOverlapped* ov = (struct NtOverlapped*)overlapped;
  memset(ov, 0, sizeof(*ov));
  ov->hEvent = event_handle;
  if (ConnectNamedPipe(pipe_handle, ov)) {
    *out_err = 0;
    return 1;
  }
  uint32_t err = GetLastError();
  if (err == kNtErrorPipeConnected) {
    *out_err = 0;
    return 1;
  }
  if (err == kNtErrorIoPending) {
    *out_err = 0;
    return 0;
  }
  *out_err = err;
  return -1;
}

void devtools_nt_disconnect_and_close_pipe(int64_t pipe_handle) {
  if (pipe_handle != 0 && pipe_handle != kNtInvalidHandleValue) {
    CancelIoEx(pipe_handle, NULL);
    DisconnectNamedPipe(pipe_handle);
    CloseHandle(pipe_handle);
  }
}

void devtools_nt_cancel_io(int64_t handle, void* overlapped) {
  if (handle != 0 && handle != kNtInvalidHandleValue) {
    CancelIoEx(handle, (struct NtOverlapped*)overlapped);
  }
}

int devtools_nt_wait_overlapped(int64_t handle, void* overlapped, int64_t event_handle,
                                int64_t stop_event, int64_t cancel_event, uint32_t* out_transferred,
                                int* out_eof, int* out_cancelled, uint32_t* out_err) {
  struct NtOverlapped* ov = (struct NtOverlapped*)overlapped;
  int64_t handles[3];
  uint32_t count = 0;
  handles[count++] = event_handle;
  if (stop_event != 0) {
    handles[count++] = stop_event;
  }
  if (cancel_event != 0) {
    handles[count++] = cancel_event;
  }
  *out_eof = 0;
  *out_cancelled = 0;
  *out_transferred = 0;
  *out_err = 0;

  uint32_t wait_rc = WaitForMultipleObjects(count, handles, 0, 0xFFFFFFFFu);
  if (wait_rc != 0u) {
    CancelIoEx(handle, ov);
    uint32_t dummy = 0;
    GetOverlappedResult(handle, ov, &dummy, 1);
    *out_cancelled = 1;
    if (wait_rc == kNtWaitFailed) {
      *out_err = GetLastError();
    }
    return 0;
  }

  uint32_t n = 0;
  if (!GetOverlappedResult(handle, ov, &n, 0)) {
    uint32_t err = GetLastError();
    if (err == kNtErrorBrokenPipe || err == kNtErrorHandleEof || err == kNtErrorNoData) {
      *out_eof = 1;
      return 1;
    }
    if (err == kNtErrorOperationAborted) {
      *out_cancelled = 1;
      return 0;
    }
    *out_err = err;
    return 0;
  }
  *out_transferred = n;
  return 1;
}

int devtools_nt_read_file_async(int64_t handle, void* buf, uint32_t cap, int64_t event_handle,
                                void* overlapped, uint32_t* out_got, int* out_pending, int* out_eof,
                                int* out_cancelled, uint32_t* out_err) {
  struct NtOverlapped* ov = (struct NtOverlapped*)overlapped;
  memset(ov, 0, sizeof(*ov));
  ov->hEvent = event_handle;
  *out_got = 0;
  *out_pending = 0;
  *out_eof = 0;
  *out_cancelled = 0;
  *out_err = 0;

  uint32_t got = 0;
  if (ReadFile(handle, buf, cap, &got, ov)) {
    *out_got = got;
    return 1;
  }
  uint32_t err = GetLastError();
  if (err == kNtErrorIoPending) {
    *out_pending = 1;
    return 1;
  }
  if (err == kNtErrorBrokenPipe || err == kNtErrorHandleEof || err == kNtErrorNoData) {
    *out_eof = 1;
    return 1;
  }
  if (err == kNtErrorOperationAborted) {
    *out_cancelled = 1;
    return 0;
  }
  *out_err = err;
  return 0;
}

int devtools_nt_write_file_async(int64_t handle, const void* buf, uint32_t len,
                                 int64_t event_handle, void* overlapped, uint32_t* out_written,
                                 int* out_pending, uint32_t* out_err) {
  struct NtOverlapped* ov = (struct NtOverlapped*)overlapped;
  memset(ov, 0, sizeof(*ov));
  ov->hEvent = event_handle;
  *out_written = 0;
  *out_pending = 0;
  *out_err = 0;

  uint32_t written = 0;
  if (WriteFile(handle, buf, len, &written, ov)) {
    *out_written = written;
    return 1;
  }
  uint32_t err = GetLastError();
  if (err == kNtErrorIoPending) {
    *out_pending = 1;
    return 1;
  }
  *out_err = err;
  return 0;
}

#else

uint32_t devtools_nt_overlapped_size(void) {
  return 32;
}
int64_t devtools_nt_create_event_manual(void) {
  return 0;
}
void devtools_nt_set_event(int64_t event_handle) {
  (void)event_handle;
}
void devtools_nt_close_handle(int64_t handle) {
  (void)handle;
}
int64_t devtools_nt_create_named_pipe(const uint16_t* name_utf16, int first_instance,
                                      uint32_t buffer_size, uint32_t* out_err) {
  (void)name_utf16;
  (void)first_instance;
  (void)buffer_size;
  *out_err = 1;
  return -1;
}
int devtools_nt_connect_named_pipe(int64_t pipe_handle, int64_t event_handle, void* overlapped,
                                   uint32_t* out_err) {
  (void)pipe_handle;
  (void)event_handle;
  (void)overlapped;
  *out_err = 1;
  return -1;
}
void devtools_nt_disconnect_and_close_pipe(int64_t pipe_handle) {
  (void)pipe_handle;
}
void devtools_nt_cancel_io(int64_t handle, void* overlapped) {
  (void)handle;
  (void)overlapped;
}
int devtools_nt_wait_overlapped(int64_t handle, void* overlapped, int64_t event_handle,
                                int64_t stop_event, int64_t cancel_event, uint32_t* out_transferred,
                                int* out_eof, int* out_cancelled, uint32_t* out_err) {
  (void)handle;
  (void)overlapped;
  (void)event_handle;
  (void)stop_event;
  (void)cancel_event;
  *out_transferred = 0;
  *out_eof = 0;
  *out_cancelled = 0;
  *out_err = 1;
  return 0;
}
int devtools_nt_read_file_async(int64_t handle, void* buf, uint32_t cap, int64_t event_handle,
                                void* overlapped, uint32_t* out_got, int* out_pending, int* out_eof,
                                int* out_cancelled, uint32_t* out_err) {
  (void)handle;
  (void)buf;
  (void)cap;
  (void)event_handle;
  (void)overlapped;
  *out_got = 0;
  *out_pending = 0;
  *out_eof = 0;
  *out_cancelled = 0;
  *out_err = 1;
  return 0;
}
int devtools_nt_write_file_async(int64_t handle, const void* buf, uint32_t len,
                                 int64_t event_handle, void* overlapped, uint32_t* out_written,
                                 int* out_pending, uint32_t* out_err) {
  (void)handle;
  (void)buf;
  (void)len;
  (void)event_handle;
  (void)overlapped;
  *out_written = 0;
  *out_pending = 0;
  *out_err = 1;
  return 0;
}

#endif
