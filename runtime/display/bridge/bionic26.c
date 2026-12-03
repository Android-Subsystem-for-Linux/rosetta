/*
 * Bionic exports C11 aligned_alloc starting at API 28. Keep a hidden local definition in
 * libgfxstream_backend.so backed by posix_memalign so API 26/27 devices share the same heap as free(3).
 */
#include <errno.h>
#include <stddef.h>
#include <stdlib.h>

__attribute__((visibility("hidden"))) void* aligned_alloc(size_t alignment, size_t size) {
    if (alignment == 0 || (alignment & (alignment - 1)) != 0 || (size % alignment) != 0) {
        errno = EINVAL;
        return NULL;
    }
    if (alignment < sizeof(void*)) {
        alignment = sizeof(void*);
    }
    void* ptr = NULL;
    int err = posix_memalign(&ptr, alignment, size);
    if (err != 0) {
        errno = err;
        return NULL;
    }
    return ptr;
}
