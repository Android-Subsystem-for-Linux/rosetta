//go:build (linux || android) && !cgo

package boot

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/inet"
)

func queryHostIfAddrs() (map[int32]inet.Interface, map[int32][]inet.InterfaceAddr, error) {
	return nil, nil, unix.ENOSYS
}
