//go:build android && arm64 && cgo

package host

/*
#cgo LDFLAGS: -lbinder_ndk
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

int asl_binder_open(
    uintptr_t raw_binder,
    int wake_eventfd,
    uintptr_t* out_client,
    char* err_buf,
    size_t err_cap);
int asl_binder_attach(
    uintptr_t client,
    const uint8_t* config,
    int32_t config_len,
    int memory_fd,
    int kill_fd,
    uint8_t** out_ready,
    int32_t* out_ready_len,
    int* out_proc_fd_dir,
    int* out_proc_limits_fd,
    char* err_buf,
    size_t err_cap);
int asl_binder_create_thread(
    uintptr_t client,
    uint32_t thread_id,
    int interrupt_fd,
    int32_t* out_tid,
    char* err_buf,
    size_t err_cap);
int asl_binder_files_updated(
    uintptr_t client,
    const uint8_t* update,
    int32_t update_len,
    const int* fds,
    int32_t fds_len,
    uint64_t* out_applied,
    char* err_buf,
    size_t err_cap);
int asl_binder_set_process_name(
    uintptr_t client,
    const uint8_t* name,
    int32_t name_len,
    char* err_buf,
    size_t err_cap);
int asl_binder_set_process_priority(
    uintptr_t client,
    int32_t nice,
    char* err_buf,
    size_t err_cap);
int asl_binder_is_dead(uintptr_t client);
void asl_binder_close(uintptr_t client);
*/
import "C"

import (
	"bytes"
	"errors"
	"fmt"
	"math"
	"os"
	"sync"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

// maxProcessNameBytes matches Linux TASK_COMM_LEN - 1 (excluding trailing NUL).
const maxProcessNameBytes = 15

// ExecutorTransport abstracts Sentry -> Executor control RPCs, FD delivery,
// procfs handle handoff at attach, and remote death notifications.
type ExecutorTransport interface {
	Attach(config []byte, memoryFD, killFD int) (ready []byte, procFdDir, procLimitsFD int, err error)
	CreateThread(threadID uint32, interruptFD int) (int32, error)
	FilesUpdated(update []byte, fds []int) (uint64, error)
	SetProcessName(name []byte) error
	SetProcessPriority(nice int) error
	Done() <-chan struct{}
	Cancel()
	Close()
}

type ndkBinderClient struct {
	mu     sync.RWMutex
	client uintptr

	doneOnce  sync.Once
	done      chan struct{}
	wakeFile  *os.File
	watchDone chan struct{}
}

func openBinderTransport(employee proxy.SpawnedExecutor) (ExecutorTransport, error) {
	eventFD, err := unix.Eventfd(0, unix.EFD_NONBLOCK|unix.EFD_CLOEXEC)
	if err != nil {
		return nil, fmt.Errorf("host: executor wake eventfd: %w", err)
	}
	raw := employee.TakeBinder()
	if raw == 0 {
		_ = unix.Close(eventFD)
		return nil, errors.New("host: executor employee returned null AIBinder")
	}
	wakeFile := os.NewFile(uintptr(eventFD), "executor-binder-wake")
	var client C.uintptr_t
	var errBuf [256]C.char
	if C.asl_binder_open(
		C.uintptr_t(raw),
		C.int(eventFD),
		&client,
		&errBuf[0],
		C.size_t(len(errBuf)),
	) != 0 {
		_ = wakeFile.Close()
		return nil, fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	c := &ndkBinderClient{
		client:    uintptr(client),
		done:      make(chan struct{}),
		wakeFile:  wakeFile,
		watchDone: make(chan struct{}),
	}
	go c.watchDeath()
	return c, nil
}

func (c *ndkBinderClient) watchDeath() {
	defer close(c.watchDone)
	defer func() { _ = c.wakeFile.Close() }()
	var buf [8]byte
	for {
		if c.isDead() {
			c.Cancel()
			return
		}
		if _, err := c.wakeFile.Read(buf[:]); err != nil {
			c.Cancel()
			return
		}
	}
}

func (c *ndkBinderClient) isDead() bool {
	c.mu.RLock()
	client := c.client
	dead := C.int(1)
	if client != 0 {
		dead = C.asl_binder_is_dead(C.uintptr_t(client))
	}
	c.mu.RUnlock()
	return dead != 0
}

func (c *ndkBinderClient) Attach(config []byte, memoryFD, killFD int) ([]byte, int, int, error) {
	if len(config) > math.MaxInt32 {
		return nil, -1, -1, errors.New("host: executor bootstrap exceeds parcel limit")
	}
	c.mu.RLock()
	defer c.mu.RUnlock()
	if c.client == 0 {
		return nil, -1, -1, errors.New("host: executor binder is closed")
	}
	var configPtr *C.uint8_t
	if len(config) > 0 {
		configPtr = (*C.uint8_t)(unsafe.Pointer(&config[0]))
	}
	var readyPtr *C.uint8_t
	var readyLen C.int32_t
	var procFdDir, procLimitsFD C.int
	var errBuf [256]C.char
	rc := C.asl_binder_attach(
		C.uintptr_t(c.client),
		configPtr,
		C.int32_t(len(config)),
		C.int(memoryFD),
		C.int(killFD),
		&readyPtr,
		&readyLen,
		&procFdDir,
		&procLimitsFD,
		&errBuf[0],
		C.size_t(len(errBuf)),
	)
	if readyPtr != nil {
		defer C.free(unsafe.Pointer(readyPtr))
	}
	if rc != 0 {
		return nil, -1, -1, fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	var ready []byte
	if readyPtr != nil && readyLen > 0 {
		ready = C.GoBytes(unsafe.Pointer(readyPtr), C.int(readyLen))
	}
	return ready, int(procFdDir), int(procLimitsFD), nil
}

func (c *ndkBinderClient) CreateThread(threadID uint32, interruptFD int) (int32, error) {
	c.mu.RLock()
	defer c.mu.RUnlock()
	if c.client == 0 {
		return 0, errors.New("host: executor binder is closed")
	}
	var tid C.int32_t
	var errBuf [256]C.char
	rc := C.asl_binder_create_thread(
		C.uintptr_t(c.client),
		C.uint32_t(threadID),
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

func (c *ndkBinderClient) FilesUpdated(update []byte, fds []int) (uint64, error) {
	if len(update) > math.MaxInt32 || len(fds) > math.MaxInt32 {
		return 0, errors.New("host: filesUpdated payload exceeds parcel limit")
	}
	c.mu.RLock()
	defer c.mu.RUnlock()
	if c.client == 0 {
		return 0, errors.New("host: executor binder is closed")
	}
	var updatePtr *C.uint8_t
	if len(update) > 0 {
		updatePtr = (*C.uint8_t)(unsafe.Pointer(&update[0]))
	}
	var cFDs []C.int
	var fdsPtr *C.int
	if len(fds) > 0 {
		cFDs = make([]C.int, len(fds))
		for i, fd := range fds {
			cFDs[i] = C.int(fd)
		}
		fdsPtr = &cFDs[0]
	}
	var applied C.uint64_t
	var errBuf [256]C.char
	rc := C.asl_binder_files_updated(
		C.uintptr_t(c.client),
		updatePtr,
		C.int32_t(len(update)),
		fdsPtr,
		C.int32_t(len(cFDs)),
		&applied,
		&errBuf[0],
		C.size_t(len(errBuf)),
	)
	if rc != 0 {
		return 0, fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	return uint64(applied), nil
}

func (c *ndkBinderClient) SetProcessName(name []byte) error {
	if len(name) > maxProcessNameBytes || bytes.IndexByte(name, 0) >= 0 {
		return fmt.Errorf("host: invalid Linux comm length=%d", len(name))
	}
	c.mu.RLock()
	defer c.mu.RUnlock()
	if c.client == 0 {
		return errors.New("host: executor binder is closed")
	}
	var namePtr *C.uint8_t
	if len(name) > 0 {
		namePtr = (*C.uint8_t)(unsafe.Pointer(&name[0]))
	}
	var errBuf [256]C.char
	rc := C.asl_binder_set_process_name(
		C.uintptr_t(c.client),
		namePtr,
		C.int32_t(len(name)),
		&errBuf[0],
		C.size_t(len(errBuf)),
	)
	if rc != 0 {
		return fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	return nil
}

func (c *ndkBinderClient) SetProcessPriority(nice int) error {
	if nice < -20 || nice > 19 {
		return fmt.Errorf("host: invalid process nice=%d", nice)
	}
	c.mu.RLock()
	defer c.mu.RUnlock()
	if c.client == 0 {
		return errors.New("host: executor binder is closed")
	}
	var errBuf [256]C.char
	rc := C.asl_binder_set_process_priority(
		C.uintptr_t(c.client),
		C.int32_t(nice),
		&errBuf[0],
		C.size_t(len(errBuf)),
	)
	if rc != 0 {
		return fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	return nil
}

func (c *ndkBinderClient) Done() <-chan struct{} {
	return c.done
}

func (c *ndkBinderClient) Cancel() {
	c.doneOnce.Do(func() { close(c.done) })
}

func (c *ndkBinderClient) Close() {
	c.Cancel()
	c.mu.Lock()
	client := c.client
	c.client = 0
	c.mu.Unlock()
	if client != 0 {
		C.asl_binder_close(C.uintptr_t(client))
		<-c.watchDone
	}
}
