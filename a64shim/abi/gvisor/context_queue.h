// Copyright 2022 The gVisor Authors.
// Licensed under the Apache License, Version 2.0 (the "License");
// See https://www.apache.org/licenses/LICENSE-2.0.
//
// This is the context_queue layout from systrap/sysmsg/sysmsg_lib.c at
// release-20260921.0. Only the protocol layout is included; the worker
// implementation is Rust.

#ifndef ROSETTA_GVISOR_CONTEXT_QUEUE_H_
#define ROSETTA_GVISOR_CONTEXT_QUEUE_H_

#include <stdint.h>

#define MAX_GUEST_CONTEXTS 4095
#define MAX_CONTEXT_QUEUE_ENTRIES (MAX_GUEST_CONTEXTS + 1)
#define INVALID_CONTEXT_ID 0xfefefefe
#define INVALID_THREAD_ID 0xfefefefe
#define CQ_INDEX_SHIFT 32
#define CQ_CONTEXT_MASK ((1UL << CQ_INDEX_SHIFT) - 1)
#define CACHE_LINE_SIZE 64

struct context_queue {
  uint32_t end;
  uint8_t _pad_end[CACHE_LINE_SIZE - 4];
  uint32_t start;
  uint8_t _pad_start[CACHE_LINE_SIZE - 4];
  uint32_t fast_path_disabled;
  uint32_t num_awake_contexts;
  uint8_t _pad_sentry_written[CACHE_LINE_SIZE - 8];
  uint32_t num_active_threads;
  uint32_t num_spinning_threads;
  uint8_t _pad_stub_written[CACHE_LINE_SIZE - 8];
  uint32_t num_threads_to_wakeup;
  uint8_t _pad_futex[CACHE_LINE_SIZE - 4];
  uint32_t num_active_contexts;
  uint32_t used_fast_path;
  uint8_t _pad_both_written[CACHE_LINE_SIZE - 8];
  uint64_t ringbuffer[MAX_CONTEXT_QUEUE_ENTRIES];
} __attribute__((aligned(CACHE_LINE_SIZE)));

#endif
