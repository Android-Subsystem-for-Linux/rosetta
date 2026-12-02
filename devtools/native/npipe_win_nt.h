#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Thin C11 bridge over Cosmopolitan's libc/nt/* headers (which use C11 _Atomic and typeof).
int devtools_nt_is_windows(void);
int64_t devtools_nt_create_event_manual(void);
void devtools_nt_set_event(int64_t event_handle);
void devtools_nt_close_handle(int64_t handle);
int64_t devtools_nt_create_named_pipe(const uint16_t* name_utf16, int first_instance,
                                      uint32_t buffer_size, uint32_t* out_err);
int devtools_nt_connect_named_pipe(int64_t pipe_handle, int64_t event_handle, void* overlapped,
                                   uint32_t* out_err);
void devtools_nt_disconnect_and_close_pipe(int64_t pipe_handle);
void devtools_nt_cancel_io(int64_t handle, void* overlapped);
int devtools_nt_wait_overlapped(int64_t handle, void* overlapped, int64_t event_handle,
                                int64_t stop_event, int64_t cancel_event, uint32_t* out_transferred,
                                int* out_eof, int* out_cancelled, uint32_t* out_err);
int devtools_nt_read_file_async(int64_t handle, void* buf, uint32_t cap, int64_t event_handle,
                                void* overlapped, uint32_t* out_got, int* out_pending, int* out_eof,
                                int* out_cancelled, uint32_t* out_err);
int devtools_nt_write_file_async(int64_t handle, const void* buf, uint32_t len,
                                 int64_t event_handle, void* overlapped, uint32_t* out_written,
                                 int* out_pending, uint32_t* out_err);
uint32_t devtools_nt_overlapped_size(void);

#ifdef __cplusplus
}
#endif
