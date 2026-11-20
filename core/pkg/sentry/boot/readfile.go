//go:build linux || android

package boot

import (
	stdcontext "context"
	"fmt"
	"io"
	"path"
	"strings"
	"sync"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

// fileReads holds the reads using this kernel outside the control lock.
// Registration and stopping both run under Runtime.mu.
type fileReads struct {
	context stdcontext.Context
	cancel  stdcontext.CancelFunc
	active  sync.WaitGroup
}

func (f *fileReads) stop() {
	if f.cancel != nil {
		f.cancel()
		f.active.Wait()
		f.cancel = nil
	}
}

func (r *Runtime) beginFileRead() (stdcontext.Context, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if err := r.requireRunningLocked(); err != nil {
		return nil, err
	}
	if r.fileReads.cancel == nil {
		r.fileReads.context, r.fileReads.cancel = stdcontext.WithCancel(stdcontext.Background())
	}
	r.fileReads.active.Add(1)
	return r.fileReads.context, nil
}

type fileReadContext struct {
	context.Context
	request stdcontext.Context
}

func (c *fileReadContext) Done() <-chan struct{} { return c.request.Done() }
func (c *fileReadContext) Err() error            { return c.request.Err() }
func (c *fileReadContext) Interrupted() bool     { return c.request.Err() != nil }

func (c *fileReadContext) Block(ready <-chan struct{}) error {
	select {
	case <-c.Done():
		return linuxerr.EINTR
	case <-ready:
		return nil
	}
}

func (c *fileReadContext) BlockOn(w waiter.Waitable, mask waiter.EventMask) bool {
	entry, ready := waiter.NewChannelEntry(mask)
	if err := w.EventRegister(&entry); err != nil {
		return false
	}
	defer w.EventUnregister(&entry)
	return c.Block(ready) == nil
}

type guestFileReader struct {
	context context.Context
	file    *vfs.FileDescription
}

func (f *guestFileReader) Read(dest []byte) (int, error) {
	if err := f.context.Err(); err != nil {
		return 0, err
	}
	n, err := f.file.Read(f.context, usermem.BytesIOSequence(dest), vfs.ReadOptions{})
	if n == 0 && err == nil {
		return 0, io.EOF
	}
	return int(n), err
}

// ReadFile lends a VFS reader to consume. The operation context also cancels
// backpressure waits when Close or Checkpoint needs to reclaim the file.
func (r *Runtime) ReadFile(caller stdcontext.Context, name string, offset, size int64, consume func(stdcontext.Context, io.Reader) error) error {
	if !path.IsAbs(name) || strings.ContainsRune(name, 0) || offset < 0 || size < 0 {
		return fmt.Errorf("boot: 无效的读取范围，路径 %q，偏移 %d，长度 %d", name, offset, size)
	}
	lifetime, err := r.beginFileRead()
	if err != nil {
		return err
	}
	defer r.fileReads.active.Done()
	request, cancel := stdcontext.WithCancel(caller)
	defer cancel()
	stopLifetime := stdcontext.AfterFunc(lifetime, cancel)
	defer stopLifetime()
	ctx := &fileReadContext{Context: r.Kernel.SupervisorContext(), request: request}
	if err := r.readFile(ctx, name, offset, size, consume); err != nil {
		return fmt.Errorf("boot: 读取容器 %q 的 %q: %w", r.ID, name, err)
	}
	return nil
}

func (r *Runtime) readFile(ctx context.Context, name string, offset, size int64, consume func(stdcontext.Context, io.Reader) error) error {
	mounts := r.initTG.Leader().GetMountNamespace()
	if mounts == nil {
		return fmt.Errorf("init 的挂载命名空间已退出")
	}
	defer mounts.DecRef(ctx)
	root := mounts.Root(ctx)
	defer root.DecRef(ctx)
	ctx = vfs.WithRoot(vfs.WithMountNamespace(ctx, mounts), root)
	file, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root: root, Start: root, Path: fspath.Parse(name), FollowFinalSymlink: true,
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_NONBLOCK})
	if err != nil {
		return err
	}
	defer file.DecRef(ctx)
	if offset != 0 {
		if _, err := file.Seek(ctx, offset, linux.SEEK_SET); err != nil {
			return err
		}
	}
	var reader io.Reader = &guestFileReader{context: ctx, file: file}
	if size != 0 {
		reader = io.LimitReader(reader, size)
	}
	return consume(ctx, reader)
}
