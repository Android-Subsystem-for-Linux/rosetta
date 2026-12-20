//go:build android && arm64

package sentry

import (
	"fmt"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/logcat"
	"gvisor.dev/gvisor/pkg/log"
)

// androidLog carries gVisor's runtime log to logcat.
var androidLog = logcat.New("Sentry")

type androidLogEmitter struct{}

func (androidLogEmitter) Emit(_ int, level log.Level, _ time.Time, format string, values ...any) {
	priority := [...]int32{logcat.Warn, logcat.Info, logcat.Debug}[level]
	androidLog.Write(priority, fmt.Sprintf(format, values...))
}

func init() {
	log.SetTarget(androidLogEmitter{})
}
