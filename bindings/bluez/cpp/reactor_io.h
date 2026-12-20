// Single-threaded epoll reactor implementing BlueZ shared io.h/timeout.h without
// the 128-FD static cap in stock mainloop.c, plus cross-thread task posting via eventfd.
#pragma once

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef void (*bluez_reactor_task_fn)(void* user_data);

int bluez_reactor_init(void);
void bluez_reactor_run(void);
void bluez_reactor_stop(void);
bool bluez_reactor_post(bluez_reactor_task_fn fn, void* user_data);

#ifdef __cplusplus
}
#endif
