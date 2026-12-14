//go:build android && arm64 && cgo

package host

/*
#cgo LDFLAGS: -lbinder_ndk
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

int rosetta_binder_open(
    uintptr_t raw_binder,
    uint32_t self_uid,
    int wake_eventfd,
    uintptr_t* out_client,
    char* err_buf,
    size_t err_cap);
int rosetta_binder_attach(
    uintptr_t client,
    const uint8_t* config,
    int32_t config_len,
    int memory_fd,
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
int rosetta_binder_files_updated(
    uintptr_t client,
    const uint8_t* update,
    int32_t update_len,
    const int* fds,
    int32_t fds_len,
    uint64_t* out_applied,
    char* err_buf,
    size_t err_cap);
int rosetta_binder_set_process_name(
    uintptr_t client,
    const uint8_t* name,
    int32_t name_len,
    char* err_buf,
    size_t err_cap);
void rosetta_binder_poll(
    uintptr_t client,
    int* out_has_snapshot,
    uint32_t* out_soft_limit,
    uint32_t* out_open_count,
    uint32_t* out_reserve,
    int* out_dead);
void rosetta_binder_close(uintptr_t client);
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

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

// maxProcessNameBytes matches Linux TASK_COMM_LEN - 1 (excluding trailing NUL).
const maxProcessNameBytes = 15

// Snapshot is the latest FD pressure headroom reported by an executor.
type Snapshot struct {
	SoftLimit uint32
	OpenCount uint32
	Reserve   uint32
}

// ExecutorTransport abstracts Sentry ↔ Executor control RPCs, FD delivery,
// reverse FD pressure snapshots, and remote death notifications.
type ExecutorTransport interface {
	Attach(config []byte, memoryFD, killFD int) ([]byte, error)
	CreateThread(sysmsgID uint32, interruptFD int) (int32, error)
	StartThread(sysmsgID uint32) error
	FilesUpdated(update []byte, fds []int) (uint64, error)
	SetProcessName(name []byte) error
	SnapshotChanged() <-chan struct{}
	TakeSnapshot() *Snapshot
	Done() <-chan struct{}
	Cancel()
	Close()
}

type ndkBinderClient struct {
	mu     sync.RWMutex
	client uintptr

	snapMu         sync.Mutex
	latestSnapshot *Snapshot
	snapshotWake   chan struct{}

	doneOnce  sync.Once
	done      chan struct{}
	wakeFile  *os.File
	watchDone chan struct{}
}

func openBinderTransport(worker proxy.SpawnedExecutor) (ExecutorTransport, error) {
	raw := worker.TakeBinder()
	if raw == 0 {
		return nil, errors.New("host: executor worker returned null AIBinder")
	}
	eventFD, err := unix.Eventfd(0, unix.EFD_NONBLOCK|unix.EFD_CLOEXEC)
	if err != nil {
		return nil, fmt.Errorf("host: executor wake eventfd: %w", err)
	}
	wakeFile := os.NewFile(uintptr(eventFD), "executor-binder-wake")
	var client C.uintptr_t
	var errBuf [256]C.char
	if C.rosetta_binder_open(
		C.uintptr_t(raw),
		C.uint32_t(os.Getuid()),
		C.int(eventFD),
		&client,
		&errBuf[0],
		C.size_t(len(errBuf)),
	) != 0 {
		_ = wakeFile.Close()
		return nil, fmt.Errorf("host: %s", C.GoString(&errBuf[0]))
	}
	c := &ndkBinderClient{
		client:       uintptr(client),
		snapshotWake: make(chan struct{}, 1),
		done:         make(chan struct{}),
		wakeFile:     wakeFile,
		watchDone:    make(chan struct{}),
	}
	go c.watchEvents()
	return c, nil
}

func (c *ndkBinderClient) watchEvents() {
	defer close(c.watchDone)
	defer func() { _ = c.wakeFile.Close() }()
	var buf [8]byte
	for {
		if c.pollMailbox() {
			return
		}
		if _, err := c.wakeFile.Read(buf[:]); err != nil {
			c.Cancel()
			return
		}
	}
}

func (c *ndkBinderClient) pollMailbox() bool {
	c.mu.RLock()
	client := c.client
	var hasSnap, dead C.int
	var softLimit, openCount, reserve C.uint32_t
	if client != 0 {
		C.rosetta_binder_poll(
			C.uintptr_t(client),
			&hasSnap,
			&softLimit,
			&openCount,
			&reserve,
			&dead,
		)
	} else {
		dead = 1
	}
	c.mu.RUnlock()

	if hasSnap != 0 {
		c.snapMu.Lock()
		c.latestSnapshot = &Snapshot{
			SoftLimit: uint32(softLimit),
			OpenCount: uint32(openCount),
			Reserve:   uint32(reserve),
		}
		c.snapMu.Unlock()
		select {
		case c.snapshotWake <- struct{}{}:
		default:
		}
	}
	if dead != 0 {
		c.Cancel()
		return true
	}
	return false
}

func (c *ndkBinderClient) Attach(config []byte, memoryFD, killFD int) ([]byte, error) {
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
	rc := C.rosetta_binder_files_updated(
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
	rc := C.rosetta_binder_set_process_name(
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

func (c *ndkBinderClient) SnapshotChanged() <-chan struct{} {
	return c.snapshotWake
}

func (c *ndkBinderClient) TakeSnapshot() *Snapshot {
	c.snapMu.Lock()
	defer c.snapMu.Unlock()
	snap := c.latestSnapshot
	c.latestSnapshot = nil
	return snap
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
		C.rosetta_binder_close(C.uintptr_t(client))
		<-c.watchDone
	}
	c.snapMu.Lock()
	c.latestSnapshot = nil
	c.snapMu.Unlock()
}
