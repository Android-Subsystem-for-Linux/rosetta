#ifndef ROSETTA_PA_LTDL_STUB_H
#define ROSETTA_PA_LTDL_STUB_H

/* Embedded PulseAudio disables dynamic module loading (disallow_module_loading = true).
 * Provide minimal ltdl declarations so libpulsecore builds without GNU libtool/libltdl. */
#include <stddef.h>

typedef void* lt_dlhandle;

static inline const char* lt_dlgetsearchpath(void) {
  return NULL;
}
static inline lt_dlhandle lt_dlopenext(const char* filename) {
  (void)filename;
  return NULL;
}
static inline void* lt_dlsym(lt_dlhandle handle, const char* name) {
  (void)handle;
  (void)name;
  return NULL;
}
static inline int lt_dlclose(lt_dlhandle handle) {
  (void)handle;
  return 0;
}
static inline const char* lt_dlerror(void) {
  return "module loading disabled";
}

#endif
