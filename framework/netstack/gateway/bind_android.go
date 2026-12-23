//go:build android && cgo

package gateway

/*
#cgo LDFLAGS: -landroid
#include <android/multinetwork.h>
*/
import "C"

import (
	"errors"

	"golang.org/x/sys/unix"
)

func setSockNetwork(handle uint64, fd int) error {
	rc, err := C.android_setsocknetwork(C.net_handle_t(handle), C.int(fd))
	if rc == 0 {
		return nil
	}
	// 所绑网络刚刚断开或句柄已失效时归并为 ENETUNREACH，触发上层 fail-closed / ICMP 不可达。
	if err == nil || errors.Is(err, unix.EINVAL) || errors.Is(err, unix.ENONET) {
		return unix.ENETUNREACH
	}
	return err
}
