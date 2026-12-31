#ifndef FRAMEWORK_GOBIND_RT_ABI_H
#define FRAMEWORK_GOBIND_RT_ABI_H

#include <stdint.h>
#include <stdlib.h>

_Static_assert(sizeof(void*) == sizeof(int64_t), "64-bit LP64 required");

#endif
