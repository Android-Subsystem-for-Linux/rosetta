//go:build linux || android

package boot

import (
	stdcontext "context"
	"fmt"
	"io"
	"path"
	"strings"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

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
	request, finish, err := r.beginKernelIO(caller)
	if err != nil {
		return err
	}
	defer finish()
	ctx := &fileReadContext{Context: r.Kernel.SupervisorContext(), request: request}
	if err := r.readFile(ctx, name, offset, size, consume); err != nil {
		return fmt.Errorf("boot: 读取容器 %q 的 %q: %w", r.ID, name, err)
	}
	return nil
}

func (r *Runtime) readFile(ctx context.Context, name string, offset, size int64, consume func(stdcontext.Context, io.Reader) error) error {
	mounts, err := r.containerMountNamespace(r.ID)
	if err != nil {
		return err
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

// maxReadPathBytes caps ReadPathFor payloads well below the Android Binder
// transaction limit (~1 MiB) so callers cannot trigger TransactionTooLargeException.
const maxReadPathBytes = 512 << 10

func fileContentError(status hostedpb.FileStatus, msg string) *hostedpb.FileContent {
	return &hostedpb.FileContent{
		Result: &hostedpb.FileContent_Error{
			Error: &hostedpb.FileOpResult{
				Status: status,
				Error:  msg,
			},
		},
	}
}

// ReadPathFor reads a regular file from container cid's live VFS, following
// symlinks, up to maxBytes (capped at 512 KiB). Missing paths return
// FILE_STATUS_NOT_FOUND; invalid paths, non-regular files, and files larger
// than maxBytes return FILE_STATUS_INVALID_ARGUMENT.
func (r *Runtime) ReadPathFor(caller stdcontext.Context, cid, rawPath string, maxBytes int64) (*hostedpb.FileContent, error) {
	if !validGuestPath(rawPath) {
		return fileContentError(hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT, fmt.Sprintf("invalid path %q", rawPath)), nil
	}
	if maxBytes <= 0 || maxBytes > maxReadPathBytes {
		return fileContentError(hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT, fmt.Sprintf("invalid maxBytes %d", maxBytes)), nil
	}
	request, finish, err := r.beginKernelIO(caller)
	if err != nil {
		return nil, err
	}
	defer finish()
	ctx := &fileReadContext{Context: r.Kernel.SupervisorContext(), request: request}
	mounts, err := r.containerMountNamespace(cid)
	if err != nil {
		return nil, err
	}
	defer mounts.DecRef(ctx)
	root := mounts.Root(ctx)
	defer root.DecRef(ctx)
	vfsCtx := vfs.WithRoot(vfs.WithMountNamespace(ctx, mounts), root)

	file, err := r.Kernel.VFS().OpenAt(vfsCtx, r.RootCreds, &vfs.PathOperation{
		Root:               root,
		Start:              root,
		Path:               fspath.Parse(rawPath),
		FollowFinalSymlink: true,
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_NONBLOCK})
	if err != nil {
		if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
			return fileContentError(status, err.Error()), nil
		}
		return nil, fmt.Errorf("boot: 读取容器 %q 的 %q: %w", cid, rawPath, err)
	}
	defer file.DecRef(vfsCtx)

	st, err := file.Stat(vfsCtx, vfs.StatOptions{Mask: linux.STATX_TYPE})
	if err != nil {
		if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
			return fileContentError(status, err.Error()), nil
		}
		return nil, fmt.Errorf("boot: stat 容器 %q 的 %q: %w", cid, rawPath, err)
	}
	if st.Mode&linux.S_IFMT != linux.S_IFREG {
		return fileContentError(hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT, fmt.Sprintf("%q is not a regular file", rawPath)), nil
	}

	data, err := io.ReadAll(io.LimitReader(&guestFileReader{context: vfsCtx, file: file}, maxBytes+1))
	if err != nil {
		if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
			return fileContentError(status, err.Error()), nil
		}
		return nil, fmt.Errorf("boot: 读取容器 %q 的 %q: %w", cid, rawPath, err)
	}
	if int64(len(data)) > maxBytes {
		return fileContentError(hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT, fmt.Sprintf("%q exceeds %d bytes", rawPath, maxBytes)), nil
	}
	return &hostedpb.FileContent{
		Result: &hostedpb.FileContent_Data{Data: data},
	}, nil
}
