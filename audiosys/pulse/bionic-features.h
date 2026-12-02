/* The NDK headers describe multiple API levels. Private prototypes are generated from Rust. */
#if defined(HAVE_CONFIG_H) && defined(__ANDROID__)
#include <execinfo.h>
#include <pthread.h>
#include "bionic26.generated.h"

#if __ANDROID_API__ < 28
#define pthread_mutexattr_setprotocol rosetta_pa_mutexattr_setprotocol
#endif
#if __ANDROID_API__ < 33
#define backtrace rosetta_pa_backtrace
#define backtrace_symbols rosetta_pa_backtrace_symbols
#endif
#endif
