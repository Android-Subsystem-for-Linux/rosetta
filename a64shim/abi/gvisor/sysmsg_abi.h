// Copyright 2020 The gVisor Authors.
// Licensed under the Apache License, Version 2.0 (the "License");
// See https://www.apache.org/licenses/LICENSE-2.0.
//
// ARM64 protocol declarations from systrap/sysmsg/sysmsg.h and
// sysmsg_offsets.h at release-20260921.0. Executable C helpers are omitted.

#ifndef ROSETTA_GVISOR_SYSMSG_ABI_H_
#define ROSETTA_GVISOR_SYSMSG_ABI_H_

#include <signal.h>
#include <stdint.h>
#include <sys/user.h>

#define MAX_FPSTATE_LEN 3584
#define ALLOCATED_SIZEOF_THREAD_CONTEXT_STRUCT 4096

struct arch_state {
  uint32_t fp_len;
};

enum thread_state {
  THREAD_STATE_NONE,
  THREAD_STATE_DONE,
  THREAD_STATE_PREP,
  THREAD_STATE_ASLEEP,
  THREAD_STATE_INITIALIZING,
};

struct thread_context;

struct sysmsg {
  struct sysmsg* self;
  uint64_t ret_addr;
  uint64_t syshandler;
  uint64_t syshandler_stack;
  uint64_t app_stack;
  uint32_t interrupt;
  uint32_t state;
  struct thread_context* context;
  int32_t fault_jump;
  int32_t err;
  int32_t err_additional;
  int32_t err_line;
  uint64_t debug;
  uint32_t thread_id;
};

enum context_state {
  CONTEXT_STATE_NONE,
  CONTEXT_STATE_SYSCALL,
  CONTEXT_STATE_FAULT,
  CONTEXT_STATE_SYSCALL_TRAP,
  CONTEXT_STATE_SYSCALL_NEED_TRAP,
  CONTEXT_STATE_UNEXPECTED_DEATH,
  CONTEXT_STATE_INVALID,
};

struct thread_context {
  uint8_t fpstate[MAX_FPSTATE_LEN];
  uint64_t fpstate_changed;
  struct user_regs_struct ptregs;
  siginfo_t siginfo;
  int64_t signo;
  uint32_t state;
  uint32_t interrupt;
  uint32_t thread_id;
  uint32_t last_thread_id;
  uint32_t sentry_fast_path;
  uint64_t acked_time;
  uint64_t state_changed_time;
  uint64_t tls;
  uint64_t debug;
  uint64_t err;
};

#endif
