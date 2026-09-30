//go:build (android || linux) && arm64

package systrap

import (
	"context"
	"fmt"
	"sync/atomic"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/log"
)

// 宿主进程预先创建原生执行线程。这里沿用原版队列的唤醒计数，
// 唤醒已存在的线程消费上下文。
func (s *subprocess) kickWorker() bool {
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
func (s *subprocess) waitWorkerState(ctx *sharedContext) error {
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
			return fmt.Errorf("systrap: worker 状态等待失败: %w", errno)
		}
		if errno == unix.ETIMEDOUT && ctx.state() == sysmsg.ContextStateNone {
			// 临时诊断(P0):吐队列台账,定位是丢唤醒还是丢上下文。
			log.Warningf("systrap: waitWorkerState 超时 ctx=%d acked=%v active=%d toWakeup=%d activeCtx=%d",
				ctx.contextID, ctx.isAcked(),
				atomic.LoadUint32(&s.contextQueue.numActiveThreads),
				atomic.LoadUint32(&s.contextQueue.numThreadsToWakeup),
				atomic.LoadUint32(&s.contextQueue.numActiveContexts))
			probe, cancel := context.WithTimeout(context.Background(), 2*time.Second)
			err := s.worker.worker.Check(probe)
			cancel()
			if err != nil {
				s.kill()
				return errDeadSubprocess
			}
		}
		if ctx.state() == sysmsg.ContextStateNone && !ctx.isAcked() && !s.contextQueue.isEmpty() {
			ctx.kicked = s.kickSysmsgThread() || ctx.kicked
		}
	}
	ctx.recordLatency()
	ctx.resetLatencyMeasures()
	return nil
}
