//go:build android && arm64

package systrap

import (
	"fmt"
	"sync/atomic"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"golang.org/x/sys/unix"
)

// Android 的 native worker 线程在 Service 出生时已建好。这里沿用
// 原版队列的唤醒计数，只将“clone 一个 stub 线程”换成唤醒现有线程。
func (s *subprocess) kickAndroidWorker() bool {
	kick, _ := s.canKickSysmsgThread()
	if !kick {
		return false
	}
	s.kickSysmsgMu.Lock()
	kick, _ = s.canKickSysmsgThread()
	if kick {
		atomic.AddUint32(&s.contextQueue.numThreadsToWakeup, 1)
	}
	s.kickSysmsgMu.Unlock()
	if kick {
		s.contextQueue.wakeupSysmsgThread()
	}
	return kick
}

// switchToApp 仍由上游实现；这个等待段只替换 ptrace stub 的线程
// 创建与运行状态探测。客体在 native worker 长时间计算时可继续运行。
func (s *subprocess) waitAndroidState(ctx *sharedContext) error {
	if s.dead.Load() {
		return errDeadSubprocess
	}
	ctx.kicked = s.kickSysmsgThread()
	for ctx.state() == sysmsg.ContextStateNone {
		if s.dead.Load() {
			return errDeadSubprocess
		}
		wait := unix.NsecToTimespec((5 * time.Second).Nanoseconds())
		errno := ctx.shared.SleepOnState(sysmsg.ContextStateNone, &wait)
		if errno != 0 && errno != unix.ETIMEDOUT && errno != unix.EINTR && errno != unix.EAGAIN {
			return fmt.Errorf("systrap: Android worker 状态等待失败: %w", errno)
		}
		if ctx.state() == sysmsg.ContextStateNone && !ctx.isAcked() && !s.contextQueue.isEmpty() {
			ctx.kicked = s.kickSysmsgThread() || ctx.kicked
		}
	}
	ctx.recordLatency()
	ctx.resetLatencyMeasures()
	return nil
}
