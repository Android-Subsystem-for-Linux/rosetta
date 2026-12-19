//go:build linux || android

// Package bluetooth provides a virtual AF_BLUETOOTH socket family and
// /sys/class/bluetooth/hci0 sysfs controller inside gVisor Sentry, bridging
// guest BlueZ and Bluetooth applications over gRPC-over-AF_UNIX to the host
// Android BluetoothTrade.
package bluetooth

import (
	"sync"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
)

var (
	stacksMu sync.RWMutex
	stacks   = make(map[*kernel.Kernel]*Stack)
)

func init() {
	socket.RegisterProvider(linux.AF_BLUETOOTH, &provider{})
}

// Install attaches a new Bluetooth stack backed by socketPath to kernel k.
// ensureHost, when non-nil, wakes or restarts the host BluetoothTrade singleton
// when dialing socketPath fails with ENOENT or ECONNREFUSED.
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
		return newL2CAPSocket(t, s, stype)
	case linux.BTPROTO_RFCOMM:
		if stype != linux.SOCK_STREAM {
			return nil, syserr.ErrSocketNotSupported
		}
		return newRFCOMMSocket(t, s, stype)
	default:
		return nil, syserr.ErrProtocolNotSupported
	}
}

func (*provider) Pair(*kernel.Task, linux.SockType, int) (*vfs.FileDescription, *vfs.FileDescription, *syserr.Error) {
	return nil, nil, syserr.ErrSocketNotSupported
}
