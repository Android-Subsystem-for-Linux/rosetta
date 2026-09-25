// Copyright 2021 The gVisor Authors.
// Licensed under the Apache License, Version 2.0 (the "License");
// See https://www.apache.org/licenses/LICENSE-2.0.
//
// Layout from systrap/syscall_thread_defs.go at release-20260921.0.

#ifndef ROSETTA_GVISOR_SYSCALL_MESSAGE_H_
#define ROSETTA_GVISOR_SYSCALL_MESSAGE_H_

#include <stdint.h>

struct syscall_sentry_message {
  uint32_t state;
  uint32_t unused;
  uint64_t sysno;
  uint64_t args[6];
};

struct syscall_stub_message {
  uint64_t ret;
};

#endif
