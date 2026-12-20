//go:build linux || android

// Package bluetooth exposes a thin AF_BLUETOOTH socket family and
// /sys/class/bluetooth/hci0 sysfs controller inside gVisor Sentry, forwarding
// HCI MGMT, L2CAP, and RFCOMM sockets over P2P D-Bus (dev.asl.Bluetooth1) +
// SCM_RIGHTS SOCK_SEQPACKET channels to host BluetoothTrade.
package bluetooth

import (
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
)

// EnsureHostFunc wakes or restarts the on-demand host BluetoothTrade singleton
// when the host UNIX socket is missing (ENOENT) or stale (ECONNREFUSED).
type EnsureHostFunc = hostdev.EnsureHostFunc

var (
	stacksMu sync.RWMutex
	stacks   = make(map[*kernel.Kernel]*Stack)
)

func init() {
	socket.RegisterProvider(linux.AF_BLUETOOTH, &provider{})
}

// Install attaches a new Bluetooth stack backed by socketPath to kernel k.
func Install(k *kernel.Kernel, socketPath string, ensureHost EnsureHostFunc) (*Stack, error) {
	s, err := NewStack(k, socketPath, ensureHost)
	if err != nil {
		return nil, err
	}
	stacksMu.Lock()
	stacks[k] = s
	stacksMu.Unlock()
	return s, nil
}

// Remove detaches s from kernel k and closes all host resources.
func Remove(k *kernel.Kernel, s *Stack) {
	if s == nil {
		return
	}
	stacksMu.Lock()
	if stacks[k] == s {
		delete(stacks, k)
	}
	stacksMu.Unlock()
	s.Close()
}

func stackForKernel(k *kernel.Kernel) *Stack {
	stacksMu.RLock()
	defer stacksMu.RUnlock()
	return stacks[k]
}

type provider struct{}

var _ socket.Provider = (*provider)(nil)

// Socket implements socket.Provider.Socket. Containers without an installed
// Bluetooth stack receive (nil, nil), which gVisor maps to EAFNOSUPPORT.
func (*provider) Socket(t *kernel.Task, stype linux.SockType, protocol int) (*vfs.FileDescription, *syserr.Error) {
	s := stackForKernel(t.Kernel())
	if s == nil {
		return nil, nil
	}
	switch protocol {
	case linux.BTPROTO_HCI:
		if stype != linux.SOCK_RAW {
			return nil, syserr.ErrSocketNotSupported
		}
		return newHCISocket(t, s, stype)
	case linux.BTPROTO_L2CAP:
		if stype != linux.SOCK_SEQPACKET && stype != linux.SOCK_STREAM && stype != linux.SOCK_DGRAM {
			return nil, syserr.ErrSocketNotSupported
		}
		return newBTSocket(t, s, stype, linux.BTPROTO_L2CAP)
	case linux.BTPROTO_RFCOMM:
		if stype != linux.SOCK_STREAM {
			return nil, syserr.ErrSocketNotSupported
		}
		return newBTSocket(t, s, stype, linux.BTPROTO_RFCOMM)
	default:
		return nil, syserr.ErrProtocolNotSupported
	}
}

func (*provider) Pair(*kernel.Task, linux.SockType, int) (*vfs.FileDescription, *vfs.FileDescription, *syserr.Error) {
	return nil, nil, syserr.ErrSocketNotSupported
}
