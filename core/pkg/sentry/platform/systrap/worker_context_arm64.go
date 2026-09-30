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
	/* 非超时唤醒计数:EINTR/EAGAIN 不走超时分支,若被信号风暴或状态
	 * 抖动连续命中,超时诊断(台账/抢占)永远不触发——挂起会静默。
	 * 计数到阈值即当作一次超时处理(诊断+自愈),并报 errno 现场。 */
	wakeups := 0
	for ctx.state() == sysmsg.ContextStateNone {
		if s.dead.Load() {
			return errDeadSubprocess
		}
		wait := unix.NsecToTimespec((5 * time.Second).Nanoseconds())
		errno := ctx.shared.SleepOnState(sysmsg.ContextStateNone, &wait)
		if errno != 0 && errno != unix.ETIMEDOUT && errno != unix.EINTR && errno != unix.EAGAIN {
			return fmt.Errorf("systrap: worker 状态等待失败: %w", errno)
		}
		if errno == unix.ETIMEDOUT {
			wakeups = 0
		} else if errno != 0 {
			wakeups++
			if wakeups == 1000 {
				log.Warningf("systrap: waitWorkerState ctx=%d 连续 %d 次非超时唤醒(errno=%d),视同超时诊断;疑似信号风暴或状态抖动",
					ctx.contextID, wakeups, errno)
			}
			if wakeups < 1000 {
				continue
			}
			wakeups = 0
		}
		if errno == unix.ETIMEDOUT && ctx.state() == sysmsg.ContextStateNone {
			/* 楔住形态台账(常驻判定,两个分支互补):
			 * (a) 环空且账面在飞归零——ctx 被发布过却既没人跑也无人
			 *     持有,在途中被丢弃(幽灵);
			 * (b) 环空但账面在飞>0——ctx 被执行端取走(AckedTime 为
			 *     取走时刻)却迟迟不归还,长跑饿死了包括本 ctx 在内的
			 *     一切等待者。 */
			if s.contextQueue.isEmpty() {
				if atomic.LoadUint32(&s.contextQueue.numActiveContexts) == 0 {
					log.Warningf("systrap: 幽灵上下文 ctx=%d: 状态=None 但环空且无在飞(active=%d spinning=%d toWakeup=%d activeCtx=%d start=%d end=%d)",
						ctx.contextID,
						atomic.LoadUint32(&s.contextQueue.numActiveThreads),
						atomic.LoadUint32(&s.contextQueue.numSpinningThreads),
						atomic.LoadUint32(&s.contextQueue.numThreadsToWakeup),
						atomic.LoadUint32(&s.contextQueue.numActiveContexts),
						atomic.LoadUint32(&s.contextQueue.start),
						atomic.LoadUint32(&s.contextQueue.end))
				} else {
					log.Warningf("systrap: ctx=%d 饿死:环空但 activeCtx=%d(被取走未归还)",
						ctx.contextID,
						atomic.LoadUint32(&s.contextQueue.numActiveContexts))
				}
			}
			probe, cancel := context.WithTimeout(context.Background(), 2*time.Second)
			err := s.worker.worker.Check(probe)
			cancel()
			if err != nil {
				s.kill()
				return errDeadSubprocess
			}
			/* 饥饿自愈:抢占长跑不归还的上下文(楔住的两层根因:
			 * 翻译发散循环或纯计算客体 + canKick 拒踢)。 */
			s.preemptStarvedWorkerContext(2 * time.Second)
		}
		if ctx.state() == sysmsg.ContextStateNone && !ctx.isAcked() && !s.contextQueue.isEmpty() {
			ctx.kicked = s.kickSysmsgThread() || ctx.kicked
			/* 看门狗(常驻,仅在反复踢不动时说话):队列台账是丢唤醒
			 * 类挂起的唯一现场。 */
			if !ctx.kicked {
				log.Warningf("systrap: waitWorkerState 踢不动 ctx=%d acked=%v active=%d toWakeup=%d activeCtx=%d start=%d end=%d",
					ctx.contextID, ctx.isAcked(),
					atomic.LoadUint32(&s.contextQueue.numActiveThreads),
					atomic.LoadUint32(&s.contextQueue.numThreadsToWakeup),
					atomic.LoadUint32(&s.contextQueue.numActiveContexts),
					atomic.LoadUint32(&s.contextQueue.start),
					atomic.LoadUint32(&s.contextQueue.end))
			}
		}
	}
	ctx.recordLatency()
	ctx.resetLatencyMeasures()
	return nil
}

/* preemptStarvedWorkerContext 扫出"被取走且超过阈值未归还"的上下文
 * (State=None 且 AckedTime 早于阈值):执行线程正在跑它的长用户态段。
 * 正常段应在 syscall/fault/安全点处很快归还;长跑不归还只有两种可能——
 * 翻译引入的发散循环(须捕获活体 PC 修翻译)或纯计算客体(调度公平也
 * 要求抢占)。处置与上游 interruptStub 同根:置 Interrupt;执行端下一
 * 次块入口安全点捕获活体寄存器、以 SIGCHLD 归还,线程回到队列拾取被
 * 饿死的上下文——楔住自愈。捕获的 PC 落在该槽 ptregs(随即读出上报),
 * 是定位发散翻译的现场。全用上游自带字段,不新增协议。 */
func (s *subprocess) preemptStarvedWorkerContext(runThreshold time.Duration) {
	if s.dead.Load() {
		return
	}
	freq := cputicksFreq()
	if freq == 0 {
		return
	}
	now := uint64(cputicks())
	threshold := uint64(runThreshold) * freq / uint64(time.Second)
	for id := uint64(0); id < maxGuestContexts; id++ {
		tc := s.getThreadContextFromID(id)
		if tc.State.Get() != sysmsg.ContextStateNone {
			continue
		}
		acked := atomic.LoadUint64(&tc.AckedTime)
		if acked == ackReset || now < acked || now-acked < threshold {
			continue
		}
		atomic.StoreUint32(&tc.Interrupt, 1)
		/* 抢占生效在长跑线程的下一个块入口(发散循环也应命中,其每
		 * 次迭代都过安全点前缀);留一拍再采样,判别两种形态:
		 * AckedTime 在变=ctx 被反复取走(哨兵↔执行端故障乒乓,
		 * interrupt 每轮被哨兵清掉,安全点永远不触发);
		 * AckedTime 不变=取走后卡死在执行端(持有线程号见日志)。 */
		holder := atomic.LoadUint32(&tc.ThreadID)
		ackedAt := acked
		time.Sleep(200 * time.Millisecond)
		pc := atomic.LoadUint64(&tc.Regs.Pc)
		log.Warningf("systrap: 抢占长跑上下文 ctx=%d run>=%dms interrupt=1 (饥饿看门狗;pc=%#x state=%d holder=%d acked变=%v)",
			id, runThreshold.Milliseconds(), pc, tc.State.Get(), holder,
			atomic.LoadUint64(&tc.AckedTime) != ackedAt)
	}
}
