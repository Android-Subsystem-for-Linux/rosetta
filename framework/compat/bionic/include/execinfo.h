#pragma once
#pragma GCC system_header
#include_next <execinfo.h>

/* Runtime Bionic API 29-32 compatibility for <execinfo.h> (introduced in API 33). */
#if defined(__ANDROID__) && defined(__ANDROID_API__) && __ANDROID_API__ < 33 && \
    !defined(__ANDROID_UNAVAILABLE_SYMBOLS_ARE_WEAK__)

#ifdef __cplusplus
extern "C" {
#endif

int backtrace(void** buffer, int size) __asm__("bionic_compat_backtrace");
char** backtrace_symbols(void* const* buffer, int size) __asm__("bionic_compat_backtrace_symbols");
void backtrace_symbols_fd(void* const* buffer, int size,
                          int fd) __asm__("bionic_compat_backtrace_symbols_fd");

#ifdef __cplusplus
}
#endif

#endif
