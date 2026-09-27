//go:build android && arm64 && cgo

// Package a64shim 是 Go 到 Rust shim 的唯一原生入口。
package a64shim

/*
#include "rosetta_shim.h"
*/
import "C"

import "fmt"

type GuestWindow struct {
	// Lo 与 Hi 是 guest 逻辑边界；worker 的宿主基址只存于 Rust。
	Lo uint64
	Hi uint64
}

func Window() (GuestWindow, error) {
	var lo, hi C.uint64_t
	if C.rosetta_guest_window(&lo, &hi) != 0 {
		return GuestWindow{}, fmt.Errorf("a64shim: 客体地址窗未预留")
	}
	return GuestWindow{Lo: uint64(lo), Hi: uint64(hi)}, nil
}

// StartWorker 接收调用方仍持有的 FD；Rust 复制 courier FD 并映射其余 FD。
// 一个 Android worker Service PID 只能启动一次。
func StartWorker(queueFD, contextsFD, syscallFD, courierFD, nativeThreads int) error {
	if nativeThreads <= 0 {
		return fmt.Errorf("a64shim: 原生线程数非法")
	}
	if C.rosetta_worker_start_from_fds(
		C.int32_t(queueFD), C.int32_t(contextsFD),
		C.int32_t(syscallFD), C.int32_t(courierFD),
		C.size_t(nativeThreads),
	) != 0 {
		return fmt.Errorf("a64shim: worker 共享执行端启动失败")
	}
	return nil
}

func InvalidateCode(start, length uint64) error {
	if C.rosetta_worker_invalidate_code(C.uint64_t(start), C.uint64_t(length)) != 0 {
		return fmt.Errorf("a64shim: Gum 代码失效失败")
	}
	return nil
}

func RegisterCode(start, length uint64) error {
	if C.rosetta_worker_register_code(C.uint64_t(start), C.uint64_t(length)) != 0 {
		return fmt.Errorf("a64shim: 可执行代码登记失败")
	}
	return nil
}

func UnregisterCode(start, length uint64) error {
	if C.rosetta_worker_unregister_code(C.uint64_t(start), C.uint64_t(length)) != 0 {
		return fmt.Errorf("a64shim: 可执行代码撤销失败")
	}
	return nil
}
