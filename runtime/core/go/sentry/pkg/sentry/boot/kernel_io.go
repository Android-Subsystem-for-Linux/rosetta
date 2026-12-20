//go:build linux || android

package boot

import (
	"context"
	"sync"
)

// kernelIO owns external operations that lend out kernel resources without
// holding Runtime.mu. Registration and stopping both run under Runtime.mu.
type kernelIO struct {
	context context.Context
	cancel  context.CancelFunc
	active  sync.WaitGroup
}

func (k *kernelIO) stop() {
	if k.cancel != nil {
		k.cancel()
		k.active.Wait()
		k.cancel = nil
	}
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
