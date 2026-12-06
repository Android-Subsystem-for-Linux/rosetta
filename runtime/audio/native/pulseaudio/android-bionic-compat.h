#ifndef ROSETTA_PA_BIONIC_COMPAT_H
#define ROSETTA_PA_BIONIC_COMPAT_H

/* Runtime Bionic API 26-32 compatibility for embedded PulseAudio. */
#if defined(HAVE_CONFIG_H) && defined(__ANDROID__) && !defined(ROSETTA_PA_BIONIC_COMPAT_IMPL)
#include <execinfo.h>
#include <pthread.h>

#ifdef __cplusplus
extern "C" {
#endif

int rosetta_pa_mutexattr_setprotocol(pthread_mutexattr_t *attr, int protocol);
int rosetta_pa_backtrace(void **frames, int count);
char **rosetta_pa_backtrace_symbols(void *const *frames, int count);

#ifdef __cplusplus
}
#endif

#if __ANDROID_API__ < 28
#define pthread_mutexattr_setprotocol rosetta_pa_mutexattr_setprotocol
#endif

#if __ANDROID_API__ < 33
#define backtrace rosetta_pa_backtrace
#define backtrace_symbols rosetta_pa_backtrace_symbols
#endif
#endif

#endif
