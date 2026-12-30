//go:build android && arm64

package sentry

import (
	"cmp"
	"context"
	"errors"
	"slices"

	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/usb"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

type usbPendingEvent struct {
	attached bool
	snap     proxy.USBDeviceSnapshot
	deviceID uint32
}

type sentryUSBHost struct {
	host *hostedhost.Host
}

func (h sentryUSBHost) OpenDevice(ctx context.Context, deviceID uint32, requestPermission bool) (usb.OpenResult, error) {
	res, err := h.host.OpenUSBDevice(ctx, int64(deviceID), requestPermission)
	if err != nil {
		if errors.Is(ctx.Err(), context.DeadlineExceeded) {
			return usb.OpenResult{FD: -1}, linuxerr.ETIMEDOUT
		}
		if ctx.Err() != nil {
			return usb.OpenResult{FD: -1}, linuxerr.EINTR
		}
		return usb.OpenResult{FD: -1}, linuxerr.EIO
	}
	if res.Errno != 0 {
		if res.FD >= 0 {
			_ = unix.Close(int(res.FD))
		}
		return usb.OpenResult{FD: -1}, linuxerr.ErrorFromUnix(unix.Errno(res.Errno))
	}
	if res.FD < 0 {
		return usb.OpenResult{FD: -1}, linuxerr.EIO
	}
	return usb.OpenResult{
		FD:             int(res.FD),
		Serial:         res.Serial,
		RawDescriptors: res.RawDescriptors,
	}, nil
}

func (h sentryUSBHost) ReleaseLease() {
	h.host.ReleaseUSBLease()
}

// USBDeviceAttached pushes an attached or updated Android USB device snapshot
// into this Sentry's virtual USB Hub (or buffers it before the kernel boots).
func (s *Sentry) USBDeviceAttached(ctx context.Context, snap proxy.USBDeviceSnapshot) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	s.usbMu.Lock()
	defer s.usbMu.Unlock()
	if s.usbClosed {
		return nil
	}
	if s.usbHub != nil {
		s.usbHub.OnDeviceAttached(snap)
		return nil
	}
	if s.usbBuilding {
		s.usbPending = append(s.usbPending, usbPendingEvent{attached: true, snap: snap})
		return nil
	}
	if s.usbSnapshots == nil {
		s.usbSnapshots = make(map[uint32]proxy.USBDeviceSnapshot)
	}
	s.usbSnapshots[snap.DeviceID] = snap
	return nil
}

// USBDeviceDetached removes a detached Android USB device from this Sentry's
// virtual USB Hub (or removes it from the pre-boot snapshot map).
func (s *Sentry) USBDeviceDetached(ctx context.Context, deviceID int64) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	id := uint32(deviceID)
	s.usbMu.Lock()
	defer s.usbMu.Unlock()
	if s.usbClosed {
		return nil
	}
	if s.usbHub != nil {
		s.usbHub.OnDeviceDetached(id)
		return nil
	}
	if s.usbBuilding {
		s.usbPending = append(s.usbPending, usbPendingEvent{attached: false, deviceID: id})
		return nil
	}
	delete(s.usbSnapshots, id)
	return nil
}

// prepareUSBForBuild snapshots initially attached devices in deterministic
// ascending DeviceID order and begins buffering concurrent hotplug events
// while boot.NewWithOptions + Stage run outside s.usbMu.
func (s *Sentry) prepareUSBForBuild() []usb.DeviceSnapshot {
	s.usbMu.Lock()
	defer s.usbMu.Unlock()
	if s.usbClosed {
		return nil
	}
	s.usbBuilding = true
	s.usbPending = nil
	out := make([]usb.DeviceSnapshot, 0, len(s.usbSnapshots))
	for _, snap := range s.usbSnapshots {
		out = append(out, snap)
	}
	slices.SortFunc(out, func(a, b usb.DeviceSnapshot) int {
		return cmp.Compare(a.DeviceID, b.DeviceID)
	})
	return out
}

// rollbackUSBBuild replays any buffered hotplug events back into s.usbSnapshots
// if build() or runtime publication fails before publishUSBHub runs.
func (s *Sentry) rollbackUSBBuild() {
	s.usbMu.Lock()
	defer s.usbMu.Unlock()
	if !s.usbBuilding {
		return
	}
	for _, ev := range s.usbPending {
		if ev.attached {
			if s.usbSnapshots == nil {
				s.usbSnapshots = make(map[uint32]proxy.USBDeviceSnapshot)
			}
			s.usbSnapshots[ev.snap.DeviceID] = ev.snap
		} else {
			delete(s.usbSnapshots, ev.deviceID)
		}
	}
	s.usbPending = nil
	s.usbBuilding = false
}

// publishUSBHub publishes the live Hub and atomically drains any hotplug events
// buffered during build/Stage before guest init starts.
func (s *Sentry) publishUSBHub(hub *usb.Hub) {
	s.usbMu.Lock()
	defer s.usbMu.Unlock()
	pending := s.usbPending
	s.usbPending = nil
	s.usbBuilding = false
	s.usbSnapshots = nil
	if s.usbClosed || hub == nil {
		return
	}
	s.usbHub = hub
	for _, ev := range pending {
		if ev.attached {
			hub.OnDeviceAttached(ev.snap)
		} else {
			hub.OnDeviceDetached(ev.deviceID)
		}
	}
}

func (s *Sentry) closeUSBState() {
	s.usbMu.Lock()
	s.usbClosed = true
	s.usbHub = nil
	s.usbSnapshots = nil
	s.usbPending = nil
	s.usbBuilding = false
	s.usbMu.Unlock()
}
