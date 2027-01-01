//go:build android && arm64

package sentry

import (
	"context"
	"slices"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/powersupply"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/usb"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/platform/asl"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
)

type launchBuildInputs struct {
	hosted       *asl.Platform
	memory       *pgalloc.MemoryFile
	stdio        [3]int
	initialPEM   []byte
	initialUSB   []usb.DeviceSnapshot
	initialPower powersupply.Snapshot
}

// powerSupplyState owns Sentry's power_supply snapshot buffer and live Hub.
// Its mutex is disjoint from Sentry.mu, caCertsApplyMu, and usbMu.
// Lock order: shutdownMu -> power.mu -> power.hub.applyMu -> power.hub.mu.
type powerSupplyState struct {
	mu       sync.Mutex
	snapshot proxy.PowerSupplySnapshot
	building bool
	pending  *proxy.PowerSupplySnapshot
	hub      *powersupply.Hub
	closed   bool
}

func clonePowerSupplySnapshot(snap proxy.PowerSupplySnapshot) proxy.PowerSupplySnapshot {
	if snap.Peripherals != nil {
		snap.Peripherals = slices.Clone(snap.Peripherals)
	}
	return snap
}

// UpdatePowerSupply pushes a fresh full host power_supply snapshot into this
// Sentry's virtual /sys/class/power_supply Hub (or buffers the latest snapshot
// before the kernel finishes booting or restoring).
func (s *Sentry) UpdatePowerSupply(ctx context.Context, snap proxy.PowerSupplySnapshot) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	cloned := clonePowerSupplySnapshot(snap)
	s.power.mu.Lock()
	defer s.power.mu.Unlock()
	if s.power.closed {
		return nil
	}
	if s.power.hub != nil {
		s.power.hub.Update(cloned)
		return nil
	}
	if s.power.building {
		s.power.pending = &cloned
		return nil
	}
	s.power.snapshot = cloned
	return nil
}

// preparePowerSupplyForBuild snapshots the latest host power state and starts
// buffering concurrent updates while boot.NewWithOptions/Stage or Restore runs.
func (s *Sentry) preparePowerSupplyForBuild() powersupply.Snapshot {
	s.power.mu.Lock()
	defer s.power.mu.Unlock()
	if s.power.closed {
		return powersupply.Snapshot{}
	}
	s.power.building = true
	s.power.pending = nil
	return clonePowerSupplySnapshot(s.power.snapshot)
}

// rollbackPowerSupplyBuild restores the latest buffered snapshot if build() or
// runtime publication fails before publishPowerSupplyHub runs.
func (s *Sentry) rollbackPowerSupplyBuild() {
	s.power.mu.Lock()
	defer s.power.mu.Unlock()
	if !s.power.building {
		return
	}
	if s.power.pending != nil {
		s.power.snapshot = *s.power.pending
	}
	s.power.pending = nil
	s.power.building = false
}

// publishPowerSupplyHub publishes the live Hub and applies the latest snapshot
// received while build/Stage/Restore was in progress.
func (s *Sentry) publishPowerSupplyHub(hub *powersupply.Hub) {
	s.power.mu.Lock()
	defer s.power.mu.Unlock()
	pending := s.power.pending
	s.power.pending = nil
	s.power.building = false
	s.power.snapshot = proxy.PowerSupplySnapshot{}
	if s.power.closed || hub == nil {
		return
	}
	s.power.hub = hub
	if pending != nil {
		hub.Update(*pending)
	}
}

func (s *Sentry) closePowerSupplyState() {
	s.power.mu.Lock()
	s.power.closed = true
	s.power.hub = nil
	s.power.snapshot = proxy.PowerSupplySnapshot{}
	s.power.pending = nil
	s.power.building = false
	s.power.mu.Unlock()
}
