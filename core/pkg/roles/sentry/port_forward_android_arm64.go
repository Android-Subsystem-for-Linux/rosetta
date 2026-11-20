//go:build android && arm64

package sentry

import (
	"fmt"
	"math"
)

func (s *Sentry) ConnectLoopbackTCP(port int64) (int, error) {
	if port <= 0 || port > math.MaxUint16 {
		return -1, fmt.Errorf("sentry: 无效的 TCP 端口 %d", port)
	}
	runtime, err := s.current()
	if err != nil {
		return -1, err
	}
	return runtime.ConnectLoopbackTCP(s.done, uint16(port))
}
