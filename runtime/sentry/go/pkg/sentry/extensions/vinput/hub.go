//go:build linux || android

package vinput

import (
	"encoding/binary"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const maxInputPacketBytes = max(inputPacketHeaderBytes+inputMaxEventsPerPacket*sizeInputEvent, inputGeometryPacketBytes)

type rawInputEvent struct {
	sec   int64
	usec  int64
	etype uint16
	code  uint16
	value int32
}

// Hub owns the 6 virtual evdev devices and pumps host input packets from socketPath.
type Hub struct {
	socketPath string
	monoClock  ktime.Clock
	realClock  ktime.Clock
	devs       [NumDevices]*evdevDevice

	closeOnce sync.Once
	closed    atomic.Bool
	stopCh    chan struct{}
	pumpWG    sync.WaitGroup
	connMu    sync.Mutex
	connFD    int
}

// NewHub creates a virtual evdev hub backed by socketPath (<dir>/input).
// monoClock and realClock provide the guest kernel's CLOCK_MONOTONIC / CLOCK_REALTIME domains so
// libinput event timestamps match guest clock_gettime(CLOCK_MONOTONIC).
func NewHub(socketPath string, monoClock, realClock ktime.Clock) *Hub {
	h := &Hub{
		socketPath: socketPath,
		monoClock:  monoClock,
		realClock:  realClock,
		stopCh:     make(chan struct{}),
		connFD:     -1,
	}
	specs := defaultDeviceSpecs()
	for i := range specs {
		h.devs[i] = newEvdevDevice(h, specs[i])
	}
	if socketPath != "" {
		h.pumpWG.Add(1)
		go func() {
			defer h.pumpWG.Done()
			h.pumpLoop()
		}()
	}
	return h
}

// Register installs /dev/input/event0..5 (char 13:64..69, 0666) in vfsObj.
func (h *Hub) Register(vfsObj *vfs.VirtualFilesystem) error {
	for i, d := range h.devs {
		err := vfsObj.RegisterDevice(vfs.CharDevice, CharMajor, d.spec.minor, d, &vfs.RegisterDeviceOptions{
			GroupName: "input",
			Pathname:  fmt.Sprintf("input/event%d", i),
			FilePerms: 0o666,
		})
		if err != nil {
			return err
		}
	}
	return nil
}

// Close stops the host input pump goroutine and waits for it to exit.
func (h *Hub) Close() {
	h.closeOnce.Do(func() {
		h.closed.Store(true)
		close(h.stopCh)
		h.connMu.Lock()
		if h.connFD >= 0 {
			_ = unix.Shutdown(h.connFD, unix.SHUT_RDWR)
		}
		h.connMu.Unlock()
	})
	h.pumpWG.Wait()
}

func (h *Hub) waitRetry() bool {
	timer := time.NewTimer(50 * time.Millisecond)
	defer timer.Stop()
	select {
	case <-h.stopCh:
		return false
	case <-timer.C:
		return !h.closed.Load()
	}
}

func (h *Hub) pumpLoop() {
	buf := make([]byte, maxInputPacketBytes)
	for !h.closed.Load() {
		fd, err := hostdev.DialSeqpacket(h.socketPath)
		if err != nil {
			if !h.waitRetry() {
				return
			}
			continue
		}
		h.connMu.Lock()
		if h.closed.Load() {
			h.connMu.Unlock()
			_ = unix.Close(fd)
			return
		}
		h.connFD = fd
		h.connMu.Unlock()

		for !h.closed.Load() {
			n, _, flags, _, rerr := unix.Recvmsg(fd, buf, nil, 0)
			if rerr != nil {
				if errors.Is(rerr, unix.EINTR) {
					continue
				}
				break
			}
			if flags&unix.MSG_TRUNC != 0 {
				log.Warningf("vinput: dropping truncated input packet (got %d bytes, buffer %d bytes)", n, len(buf))
				continue
			}
			if n < inputPacketHeaderBytes {
				if n == 0 {
					break
				}
				continue
			}
			h.dispatchPacket(buf[:n])
		}

		h.connMu.Lock()
		if h.connFD == fd {
			h.connFD = -1
		}
		h.connMu.Unlock()
		_ = unix.Close(fd)
		if !h.waitRetry() {
			return
		}
	}
}

func (h *Hub) dispatchPacket(pkt []byte) {
	devIdx := pkt[0]
	if devIdx == PacketDevGeometry {
		if len(pkt) >= inputGeometryPacketBytes {
			targetDevIdx := int(pkt[inputGeomOffTargetDevIdx])
			widthMM := binary.LittleEndian.Uint32(pkt[inputGeomOffWidthMM : inputGeomOffWidthMM+4])
			heightMM := binary.LittleEndian.Uint32(pkt[inputGeomOffHeightMM : inputGeomOffHeightMM+4])
			h.UpdateDeviceGeometry(targetDevIdx, widthMM, heightMM)
		}
		return
	}
	if int(devIdx) >= NumDevices {
		return
	}
	count := int(pkt[1])
	if count == 0 || len(pkt) < inputPacketHeaderBytes+count*sizeInputEvent {
		return
	}
	events := make([]rawInputEvent, count)
	for i := range count {
		off := inputPacketHeaderBytes + i*sizeInputEvent
		events[i] = rawInputEvent{
			sec:   int64(binary.LittleEndian.Uint64(pkt[off+inputEvtOffSec : off+inputEvtOffSec+8])),
			usec:  int64(binary.LittleEndian.Uint64(pkt[off+inputEvtOffUsec : off+inputEvtOffUsec+8])),
			etype: binary.LittleEndian.Uint16(pkt[off+inputEvtOffType : off+inputEvtOffType+2]),
			code:  binary.LittleEndian.Uint16(pkt[off+inputEvtOffCode : off+inputEvtOffCode+2]),
			value: int32(binary.LittleEndian.Uint32(pkt[off+inputEvtOffValue : off+inputEvtOffValue+4])),
		}
	}
	h.devs[devIdx].inject(events)
}

// UpdateDeviceGeometry updates absinfo resolution (units/mm) for X/Y axes present on devIdx.
func (h *Hub) UpdateDeviceGeometry(devIdx int, widthMM, heightMM uint32) {
	if devIdx < 0 || devIdx >= NumDevices || widthMM == 0 || heightMM == 0 {
		return
	}
	resX := int32(max(uint32(1), (absCoordMax+1)/widthMM))
	resY := int32(max(uint32(1), (absCoordMax+1)/heightMM))
	d := h.devs[devIdx]
	d.mu.Lock()
	for _, code := range []uint16{absX, absMTPositionX} {
		if info, ok := d.absState[code]; ok {
			info.resolution = resX
			d.absState[code] = info
		}
	}
	for _, code := range []uint16{absY, absMTPositionY} {
		if info, ok := d.absState[code]; ok {
			info.resolution = resY
			d.absState[code] = info
		}
	}
	d.mu.Unlock()
}

// InjectEvents allows tests or in-process callers to feed evdev events directly.
func (h *Hub) InjectEvents(devIdx int, events []byte) error {
	if devIdx < 0 || devIdx >= NumDevices || len(events)%sizeInputEvent != 0 {
		return linuxerr.EINVAL
	}
	count := len(events) / sizeInputEvent
	out := make([]rawInputEvent, count)
	for i := range count {
		off := i * sizeInputEvent
		out[i] = rawInputEvent{
			sec:   int64(binary.LittleEndian.Uint64(events[off : off+8])),
			usec:  int64(binary.LittleEndian.Uint64(events[off+8 : off+16])),
			etype: binary.LittleEndian.Uint16(events[off+16 : off+18]),
			code:  binary.LittleEndian.Uint16(events[off+18 : off+20]),
			value: int32(binary.LittleEndian.Uint32(events[off+20 : off+24])),
		}
	}
	h.devs[devIdx].inject(out)
	return nil
}
