//go:build linux || android

package boot

import (
	"context"
	"fmt"
	"sync"
)

// kernelIO owns external operations that lend out kernel resources without
// holding Runtime.mu. Registration and cancellation run under Runtime.mu, while
// waiting runs outside Runtime.mu to avoid AB-BA deadlocks with callers that
// acquire Runtime.mu inside an active kernelIO scope.
type kernelIO struct {
	context context.Context
	cancel  context.CancelFunc
	active  sync.WaitGroup
}

func (k *kernelIO) cancelLocked() {
	if k.cancel != nil {
		k.cancel()
		k.cancel = nil
	}
}

func (k *kernelIO) wait() {
	k.active.Wait()
}

func (r *Runtime) beginKernelIO(caller context.Context) (context.Context, func(), error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.beginKernelIOLocked(caller)
}

func (r *Runtime) beginKernelIOLocked(caller context.Context) (context.Context, func(), error) {
	if err := r.requireKernelLocked(); err != nil {
		return nil, nil, err
	}
	if r.checkpointing {
		return nil, nil, fmt.Errorf("boot: 容器正在 checkpoint，暂不可执行内核 I/O")
	}
	k := &r.kernelIO
	if k.cancel == nil {
		k.context, k.cancel = context.WithCancel(context.Background())
	}
	k.active.Add(1)
	call, cancel := context.WithCancel(caller)
	stop := context.AfterFunc(k.context, cancel)
	return call, func() {
		stop()
		cancel()
		k.active.Done()
	}, nil
}
