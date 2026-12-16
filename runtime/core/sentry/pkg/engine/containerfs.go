package engine

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/engine/internal/layer"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/containerd/errdefs"
	"github.com/moby/go-archive"
	containertypes "github.com/moby/moby/api/types/container"
	"github.com/moby/moby/v2/daemon/snapshotter"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

// containerFS implements moby's Android snapshotter.ContainerFS hook. Offline
// containers are accessed through layer.View and decorfs; running containers'
// docker cp operations route through the live Sentry VFS so overlay caches and
// tmpfs mounts stay coherent.
type containerFS struct {
	host    *decorfs.Host
	runtime *taskRuntime
	sentry  Host
}

var _ snapshotter.ContainerFS = (*containerFS)(nil)

func (f *containerFS) openView(rootfs []mount.Mount, mounts []snapshotter.BindMount) (*layer.View, error) {
	layers, err := mountLayers(rootfs)
	if err != nil {
		return nil, err
	}
	writable := len(rootfs) == 1 && !rootfs[0].ReadOnly()
	layerMounts := make([]layer.Mount, 0, len(mounts))
	for _, m := range mounts {
		layerMounts = append(layerMounts, layer.Mount{
			Destination: m.Destination,
			Source:      m.Source,
			ReadOnly:    m.ReadOnly,
		})
	}
	return layer.OpenView(f.host, layers, writable, layerMounts)
}

func (f *containerFS) ReadFile(_ context.Context, _ string, _ bool, rootfs []mount.Mount, p string) ([]byte, error) {
	v, err := f.openView(rootfs, nil)
	if err != nil {
		return nil, err
	}
	defer v.Close()
	return v.ReadFile(p)
}

func (f *containerFS) ExportRootfs(_ context.Context, _ string, _ bool, rootfs []mount.Mount, w io.Writer) error {
	v, err := f.openView(rootfs, nil)
	if err != nil {
		return err
	}
	defer v.Close()
	return v.ExportRootfs(w)
}

func (f *containerFS) Changes(_ context.Context, rootfs []mount.Mount) ([]archive.Change, error) {
	v, err := f.openView(rootfs, nil)
	if err != nil {
		return nil, err
	}
	defer v.Close()
	return v.Changes()
}

func (f *containerFS) StatRootfs(_ context.Context, rootfs []mount.Mount, p string) (os.FileMode, bool, error) {
	v, err := f.openView(rootfs, nil)
	if err != nil {
		return 0, false, err
	}
	defer v.Close()
	return v.StatRootfs(p)
}

func (f *containerFS) CopyDir(_ context.Context, rootfs []mount.Mount, srcPath, destDir string) error {
	v, err := f.openView(rootfs, nil)
	if err != nil {
		return err
	}
	defer v.Close()
	return v.CopyDir(srcPath, destDir)
}

func (f *containerFS) StatPath(ctx context.Context, id string, running bool, rootfs []mount.Mount, mounts []snapshotter.BindMount, p string) (*containertypes.PathStat, error) {
	if running {
		return f.statRunning(ctx, id, p)
	}
	v, err := f.openView(rootfs, mounts)
	if err != nil {
		return nil, err
	}
	defer v.Close()
	st, err := v.Stat(p)
	if err != nil {
		return nil, err
	}
	return &containertypes.PathStat{
		Name:       st.Name,
		Size:       st.Size,
		Mode:       st.Mode,
		Mtime:      time.Unix(st.Mtime, st.MtimeNsec),
		LinkTarget: st.LinkTarget,
	}, nil
}

func (f *containerFS) ArchivePath(ctx context.Context, id string, running bool, rootfs []mount.Mount, mounts []snapshotter.BindMount, p string, w io.Writer) error {
	if running {
		return f.archiveRunning(ctx, id, p, w)
	}
	v, err := f.openView(rootfs, mounts)
	if err != nil {
		return err
	}
	defer v.Close()
	return v.ArchivePath(p, w)
}

func (f *containerFS) ExtractToDir(ctx context.Context, id string, running bool, rootfs []mount.Mount, mounts []snapshotter.BindMount, readonlyRootfs bool, p string, opts snapshotter.ExtractOptions, r io.Reader) error {
	if running {
		return f.extractRunning(ctx, id, p, opts, r)
	}
	v, err := f.openView(rootfs, mounts)
	if err != nil {
		return err
	}
	defer v.Close()
	return v.ExtractToDir(p, readonlyRootfs, layer.ExtractOptions{
		AllowOverwriteDirWithFile: opts.AllowOverwriteDirWithFile,
		ChownUID:                  opts.ChownUID,
		ChownGID:                  opts.ChownGID,
	}, r)
}

func (f *containerFS) runningContainer(taskID string) (string, error) {
	if f.runtime == nil || f.sentry == nil {
		return "", fmt.Errorf("container %s: runtime unavailable", taskID)
	}
	cid, ok := f.runtime.containerByTaskID(taskID)
	if !ok {
		return "", fmt.Errorf("container %s: no running task: %w", taskID, errdefs.ErrNotFound)
	}
	return cid, nil
}

func (f *containerFS) statRunning(ctx context.Context, taskID, p string) (*containertypes.PathStat, error) {
	cid, err := f.runningContainer(taskID)
	if err != nil {
		return nil, err
	}
	encoded, err := goasync.AwaitBytes(ctx, func(cb goasync.BytesCompletion) goasync.CancelHandle {
		return f.sentry.StatPathAsync(cid, p, cb)
	})
	if err != nil {
		return nil, err
	}
	var st hostedpb.PathStat
	if err := proto.Unmarshal(encoded, &st); err != nil {
		return nil, fmt.Errorf("decoding PathStat for %s: %w", p, err)
	}
	switch res := st.Result.(type) {
	case *hostedpb.PathStat_Stat:
		info := res.Stat
		return &containertypes.PathStat{
			Name:       info.GetName(),
			Size:       info.GetSize(),
			Mode:       unixModeToFileMode(info.GetMode()),
			Mtime:      time.Unix(info.GetMtimeSec(), info.GetMtimeNsec()),
			LinkTarget: info.GetLinkTarget(),
		}, nil
	case *hostedpb.PathStat_Error:
		if err := fileStatusError(res.Error.GetStatus(), res.Error.GetError()); err != nil {
			return nil, err
		}
		return nil, fmt.Errorf("decoding PathStat for %s: empty error result", p)
	default:
		return nil, fmt.Errorf("decoding PathStat for %s: missing result", p)
	}
}

func (f *containerFS) archiveRunning(ctx context.Context, taskID, p string, w io.Writer) error {
	cid, err := f.runningContainer(taskID)
	if err != nil {
		return err
	}
	var pipeFDs [2]int
	if err := unix.Pipe2(pipeFDs[:], unix.O_CLOEXEC); err != nil {
		return fmt.Errorf("creating archive pipe: %w", err)
	}
	reader := os.NewFile(uintptr(pipeFDs[0]), "sentry-archive-in")
	writeFD := int64(pipeFDs[1])

	callCtx, cancel := context.WithCancel(ctx)
	defer cancel()

	errCh := make(chan error, 1)
	go func() {
		started := false
		encoded, callErr := goasync.AwaitBytes(callCtx, func(cb goasync.BytesCompletion) goasync.CancelHandle {
			started = true
			return f.sentry.ArchivePathAsync(cid, p, writeFD, cb)
		})
		if !started {
			_ = unix.Close(int(writeFD))
		}
		if callErr != nil {
			errCh <- callErr
			return
		}
		var res hostedpb.FileOpResult
		if err := proto.Unmarshal(encoded, &res); err != nil {
			errCh <- fmt.Errorf("decoding archive result: %w", err)
			return
		}
		errCh <- fileStatusError(res.GetStatus(), res.GetError())
	}()

	_, copyErr := io.Copy(w, reader)
	_ = reader.Close()
	if copyErr != nil {
		cancel()
	}
	sentryErr := <-errCh
	if copyErr != nil && errors.Is(sentryErr, context.Canceled) && ctx.Err() == nil {
		return copyErr
	}
	if sentryErr != nil {
		return sentryErr
	}
	return copyErr
}

func (f *containerFS) extractRunning(ctx context.Context, taskID, p string, opts snapshotter.ExtractOptions, r io.Reader) error {
	cid, err := f.runningContainer(taskID)
	if err != nil {
		return err
	}
	pbOpts := &hostedpb.ExtractOptions{
		AllowOverwriteDirWithFile: opts.AllowOverwriteDirWithFile,
	}
	if opts.ChownUID != nil && opts.ChownGID != nil {
		pbOpts.Chown = &hostedpb.ExtractOptions_Owner{
			Uid: uint32(*opts.ChownUID),
			Gid: uint32(*opts.ChownGID),
		}
	}
	encodedOpts, err := proto.Marshal(pbOpts)
	if err != nil {
		return fmt.Errorf("encoding extract options: %w", err)
	}

	var pipeFDs [2]int
	if err := unix.Pipe2(pipeFDs[:], unix.O_CLOEXEC); err != nil {
		return fmt.Errorf("creating extract pipe: %w", err)
	}
	readFD := int64(pipeFDs[0])
	writer := os.NewFile(uintptr(pipeFDs[1]), "sentry-extract-out")

	copyDone := make(chan error, 1)
	go func() {
		_, err := io.Copy(writer, r)
		closeErr := writer.Close()
		copyDone <- errors.Join(err, closeErr)
	}()

	started := false
	encoded, callErr := goasync.AwaitBytes(ctx, func(cb goasync.BytesCompletion) goasync.CancelHandle {
		started = true
		return f.sentry.ExtractToDirAsync(cid, p, encodedOpts, readFD, cb)
	})
	if !started {
		_ = unix.Close(int(readFD))
	}
	// f.sentry.ExtractToDirAsync has closed its copy of readFD (and Sentry closed
	// its copy), so an early error unblocks the writer goroutine with EPIPE,
	// unless r itself is blocked. Select on ctx.Done so a stalled reader cannot
	// hang cancellation.
	var copyErr error
	select {
	case copyErr = <-copyDone:
	case <-ctx.Done():
		_ = writer.Close()
		if callErr != nil {
			return callErr
		}
		return ctx.Err()
	}
	if callErr != nil {
		return callErr
	}
	var res hostedpb.FileOpResult
	if err := proto.Unmarshal(encoded, &res); err != nil {
		return fmt.Errorf("decoding extract result: %w", err)
	}
	if err := fileStatusError(res.GetStatus(), res.GetError()); err != nil {
		return err
	}
	return copyErr
}

func fileStatusError(status hostedpb.FileStatus, msg string) error {
	switch status {
	case hostedpb.FileStatus_FILE_STATUS_OK:
		return nil
	case hostedpb.FileStatus_FILE_STATUS_NOT_FOUND:
		return fmt.Errorf("%s: %w", msg, os.ErrNotExist)
	case hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT:
		return fmt.Errorf("%s: %w", msg, errdefs.ErrInvalidArgument)
	default:
		return fmt.Errorf("unexpected file operation status %v (%s)", status, msg)
	}
}

func unixModeToFileMode(m uint32) os.FileMode {
	fm := os.FileMode(m & 0o777)
	switch m & unix.S_IFMT {
	case unix.S_IFDIR:
		fm |= os.ModeDir
	case unix.S_IFLNK:
		fm |= os.ModeSymlink
	case unix.S_IFIFO:
		fm |= os.ModeNamedPipe
	case unix.S_IFSOCK:
		fm |= os.ModeSocket
	case unix.S_IFCHR:
		fm |= os.ModeDevice | os.ModeCharDevice
	case unix.S_IFBLK:
		fm |= os.ModeDevice
	}
	if m&unix.S_ISUID != 0 {
		fm |= os.ModeSetuid
	}
	if m&unix.S_ISGID != 0 {
		fm |= os.ModeSetgid
	}
	if m&unix.S_ISVTX != 0 {
		fm |= os.ModeSticky
	}
	return fm
}
