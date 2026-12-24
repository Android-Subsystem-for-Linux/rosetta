//go:build arm64

package asl

import (
	"sync"
	"sync/atomic"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
)

const (
	minIdleExecutors = 1
	maxIdleExecutors = 8
	idleExecutorTTL  = 45 * time.Second
	retireQueueDepth = 64
)

type executorPhase uint32

const (
	executorActive executorPhase = iota
	executorCleaning
	executorIdle
	executorRetiring
)

func (p executorPhase) proto() hostedpb.ExecutorPhase {
	switch p {
	case executorActive:
		return hostedpb.ExecutorPhase_ACTIVE
	case executorCleaning:
		return hostedpb.ExecutorPhase_CLEANING
	case executorIdle:
		return hostedpb.ExecutorPhase_IDLE
	case executorRetiring:
		return hostedpb.ExecutorPhase_RETIRING
	default:
		return hostedpb.ExecutorPhase_UNSPECIFIED
	}
}

// executorPool manages per-container adaptive idle executor caching and
// serialized asynchronous retirement.
type executorPool struct {
	mu               sync.Mutex
	available        []*AddressSpace
	sessions         map[string]*AddressSpace
	closing          bool
	active           int
	peak             int
	sweepGen         int
	sweep            *time.Timer
	retire           chan *AddressSpace
	retireDone       chan struct{}
	retainMemoryFile atomic.Bool
	destroyOnce      sync.Once
}

func newExecutorPool() *executorPool {
	p := &executorPool{
		sessions:   make(map[string]*AddressSpace),
		retire:     make(chan *AddressSpace, retireQueueDepth),
		retireDone: make(chan struct{}),
	}
	go p.retireLoop(p.retire, p.retireDone)
	return p
}

func (p *executorPool) registerSession(id string, as *AddressSpace) {
	p.mu.Lock()
	p.sessions[id] = as
	p.mu.Unlock()
}

func (p *executorPool) unregisterSession(id string) {
	p.mu.Lock()
	delete(p.sessions, id)
	p.mu.Unlock()
}

func (p *executorPool) fetch() (*AddressSpace, error) {
	for {
		p.mu.Lock()
		if p.closing {
			p.mu.Unlock()
			return nil, errDeadSubprocess
		}
		if len(p.available) == 0 {
			p.mu.Unlock()
			return nil, nil
		}
		idx := len(p.available) - 1
		as := p.available[idx]
		p.available[idx] = nil
		p.available = p.available[:idx]
		if as.alive() {
			as.initRefs()
			p.acquireLocked(as)
			p.mu.Unlock()
			return as, nil
		}
		p.mu.Unlock()
		p.dispose(as)
	}
}

func (p *executorPool) dispose(as *AddressSpace) {
	if err := as.dispose(); err != nil {
		p.retainMemoryFile.Store(true)
		log.Warningf("asl executor dispose failed, retaining MemoryFile: %v", err)
	}
}

func (p *executorPool) acquire(as *AddressSpace) bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.closing {
		return false
	}
	p.acquireLocked(as)
	return true
}

// acquireLocked records a live checkout; caller must hold p.mu.
func (p *executorPool) acquireLocked(as *AddressSpace) {
	p.active++
	if p.active > p.peak {
		p.peak = p.active
	}
	as.counted = true
	as.phase.Store(uint32(executorActive))
	if p.sweep != nil && len(p.available) == 0 {
		p.sweep.Stop()
		p.sweep = nil
		p.sweepGen++
	}
}

func (p *executorPool) put(as *AddressSpace) bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	if as.counted {
		as.counted = false
		if p.active > 0 {
			p.active--
		}
	}
	if p.closing || !as.alive() || !as.initialized.Load() {
		return false
	}
	as.phase.Store(uint32(executorIdle))
	if len(p.available) >= p.idleTargetLocked() {
		return false
	}
	as.resetProcessName()
	as.resetProcessPriority()
	as.idleAt = time.Now()
	p.available = append(p.available, as)
	p.scheduleIdleSweepLocked()
	return true
}

func (p *executorPool) idleTargetLocked() int {
	return min(max((p.peak+1)/2, minIdleExecutors), maxIdleExecutors)
}

func (p *executorPool) scheduleIdleSweepLocked() {
	if p.sweep != nil {
		return
	}
	p.sweepGen++
	gen := p.sweepGen
	p.sweep = time.AfterFunc(idleExecutorTTL, func() { p.sweepIdle(gen) })
}

func (p *executorPool) sweepIdle(gen int) {
	p.mu.Lock()
	if gen != p.sweepGen {
		p.mu.Unlock()
		return
	}
	p.sweep = nil
	if p.closing || len(p.available) == 0 {
		p.mu.Unlock()
		return
	}
	if p.active > 0 {
		p.peak = max(p.active, p.peak/2)
	}
	now := time.Now()
	last := len(p.available) - 1
	kept := make([]*AddressSpace, 0, len(p.available))
	var retire []*AddressSpace
	for i, as := range p.available {
		age := now.Sub(as.idleAt)
		if i == last && age < 2*idleExecutorTTL {
			kept = append(kept, as)
			continue
		}
		if age >= idleExecutorTTL {
			retire = append(retire, as)
			continue
		}
		kept = append(kept, as)
	}
	if target := p.idleTargetLocked(); len(kept) > target {
		excess := len(kept) - target
		retire = append(retire, kept[:excess]...)
		kept = append(make([]*AddressSpace, 0, target), kept[excess:]...)
	}
	p.available = kept
	if len(kept) == 0 {
		p.peak = p.active
	} else {
		p.scheduleIdleSweepLocked()
	}
	p.mu.Unlock()
	for _, as := range retire {
		p.enqueueRetire(as)
	}
}

func (p *executorPool) enqueueRetire(as *AddressSpace) {
	p.mu.Lock()
	if p.retire != nil {
		select {
		case p.retire <- as:
			p.mu.Unlock()
			return
		default:
		}
	}
	p.mu.Unlock()
	p.dispose(as)
}

func (p *executorPool) retireLoop(ch <-chan *AddressSpace, done chan<- struct{}) {
	defer close(done)
	for as := range ch {
		p.dispose(as)
	}
}

func (p *executorPool) beginShutdown() {
	p.mu.Lock()
	p.closing = true
	p.sweepGen++
	if p.sweep != nil {
		p.sweep.Stop()
		p.sweep = nil
	}
	idle := p.available
	p.available = nil
	ch, done := p.retire, p.retireDone
	p.retire, p.retireDone = nil, nil
	p.mu.Unlock()
	for _, as := range idle {
		p.dispose(as)
	}
	if ch != nil {
		close(ch)
		<-done
	}
}

func (p *executorPool) finishShutdown(mf *pgalloc.MemoryFile) {
	if !p.retainMemoryFile.Load() {
		p.destroyOnce.Do(func() { mf.Destroy() })
	}
}

func (p *executorPool) trimIdle() {
	p.mu.Lock()
	p.sweepGen++
	if p.sweep != nil {
		p.sweep.Stop()
		p.sweep = nil
	}
	idle := p.available
	p.available = nil
	p.peak = p.active
	p.mu.Unlock()
	for _, as := range idle {
		p.dispose(as)
	}
}

func (p *executorPool) usage() map[string]hostedpb.ExecutorPhase {
	p.mu.Lock()
	defer p.mu.Unlock()
	result := make(map[string]hostedpb.ExecutorPhase, len(p.sessions))
	for id, as := range p.sessions {
		result[id] = executorPhase(as.phase.Load()).proto()
	}
	return result
}
