//go:build android && arm64 && cgo

package host

/*
#cgo LDFLAGS: -lbinder_ndk
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

int rosetta_binder_open(
    uintptr_t raw_binder,
    uintptr_t* out_client,
    char* err_buf,
    size_t err_cap);
int rosetta_binder_attach(
    uintptr_t client,
    const uint8_t* config,
    int32_t config_len,
    int memory_fd,
    int control_fd,
    int kill_fd,
    uint8_t** out_ready,
    int32_t* out_ready_len,
    char* err_buf,
    size_t err_cap);
int rosetta_binder_create_thread(
    uintptr_t client,
    uint32_t sysmsg_id,
    int interrupt_fd,
    int32_t* out_tid,
    char* err_buf,
    size_t err_cap);
int rosetta_binder_start_thread(
    uintptr_t client,
    uint32_t sysmsg_id,
    char* err_buf,
    size_t err_cap);
void rosetta_binder_close(uintptr_t client);
*/
import "C"

import (
	"errors"
	"fmt"
	"math"
	"sync"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
)

type executorTransport interface {
	Attach(config []byte, memoryFD, controlFD, killFD int) ([]byte, error)
	CreateThread(sysmsgID uint32, interruptFD int) (int32, error)
	StartThread(sysmsgID uint32) error
	Close()
}

type ndkBinderClient struct {
	mu     sync.RWMutex
	client uintptr
}

func openBinderTransport(worker proxy.SpawnedExecutor) (executorTransport, error) {
	raw := worker.TakeBinder()
	if raw == 0 {
		return nil, errors.New("host: executor worker returned null AIBinder")
	}
	var client C.uintptr_t
	var errBuf [256]C.char
	if C.rosetta_binder_open(C.uintptr_t(raw), &client, &errBuf[0], C.size_t(len(errBuf))) != 0 {
		return nil, fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	return &ndkBinderClient{client: uintptr(client)}, nil
}

func (c *ndkBinderClient) Attach(config []byte, memoryFD, controlFD, killFD int) ([]byte, error) {
	if len(config) > math.MaxInt32 {
		return nil, errors.New("host: executor bootstrap exceeds parcel limit")
	}
	c.mu.RLock()
	defer c.mu.RUnlock()
	if c.client == 0 {
		return nil, errors.New("host: executor binder is closed")
	}
	var configPtr *C.uint8_t
	if len(config) > 0 {
		configPtr = (*C.uint8_t)(unsafe.Pointer(&config[0]))
	}
	var readyPtr *C.uint8_t
	var readyLen C.int32_t
	var errBuf [256]C.char
	rc := C.rosetta_binder_attach(
		C.uintptr_t(c.client),
		configPtr,
		C.int32_t(len(config)),
		C.int(memoryFD),
		C.int(controlFD),
		C.int(killFD),
		&readyPtr,
		&readyLen,
		&errBuf[0],
		C.size_t(len(errBuf)),
	)
	if rc != 0 {
		return nil, fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	if readyPtr == nil || readyLen == 0 {
		return nil, nil
	}
	defer C.free(unsafe.Pointer(readyPtr))
	return C.GoBytes(unsafe.Pointer(readyPtr), C.int(readyLen)), nil
}

func (c *ndkBinderClient) CreateThread(sysmsgID uint32, interruptFD int) (int32, error) {
	c.mu.RLock()
	defer c.mu.RUnlock()
	if c.client == 0 {
		return 0, errors.New("host: executor binder is closed")
	}
	var tid C.int32_t
	var errBuf [256]C.char
	rc := C.rosetta_binder_create_thread(
		C.uintptr_t(c.client),
		C.uint32_t(sysmsgID),
		C.int(interruptFD),
		&tid,
		&errBuf[0],
		C.size_t(len(errBuf)),
	)
	if rc != 0 {
		return 0, fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	return int32(tid), nil
}

func (c *ndkBinderClient) StartThread(sysmsgID uint32) error {
	c.mu.RLock()
	defer c.mu.RUnlock()
	if c.client == 0 {
		return errors.New("host: executor binder is closed")
	}
	var errBuf [256]C.char
	rc := C.rosetta_binder_start_thread(
		C.uintptr_t(c.client),
		C.uint32_t(sysmsgID),
		&errBuf[0],
		C.size_t(len(errBuf)),
	)
	if rc != 0 {
		return fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	return nil
}

func (c *ndkBinderClient) Close() {
	c.mu.Lock()
	client := c.client
	c.client = 0
	c.mu.Unlock()
	if client != 0 {
		C.rosetta_binder_close(C.uintptr_t(client))
	}
}
