package engine

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/engine/go/internal/layer"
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

// maxReadPathBytes bounds live container reads (e.g. /etc/passwd, /etc/group)
// through SentryControl.readPath, matching Sentry's hard cap.
const maxReadPathBytes = 512 << 10

func (f *containerFS) ReadFile(ctx context.Context, id string, running bool, rootfs []mount.Mount, mounts []snapshotter.BindMount, p string) ([]byte, error) {
	if running {
		return f.readRunning(ctx, id, p)
	}
	v, err := f.openView(rootfs, mounts)
	if err != nil {
		return nil, err
	}
	defer v.Close()
	return v.ReadFile(p)
}

func (f *containerFS) ExportRootfs(_ context.Context, rootfs []mount.Mount, w io.Writer) error {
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

func (f *containerFS) readRunning(ctx context.Context, taskID, p string) ([]byte, error) {
	cid, err := f.runningContainer(taskID)
	if err != nil {
		return nil, err
	}
	encoded, err := f.sentry.ReadPath(ctx, cid, p, maxReadPathBytes)
	if err != nil {
		return nil, err
	}
	var content hostedpb.FileContent
	if err := proto.Unmarshal(encoded, &content); err != nil {
		return nil, fmt.Errorf("decoding FileContent for %s: %w", p, err)
	}
	switch res := content.Result.(type) {
	case *hostedpb.FileContent_Data:
		return res.Data, nil
	case *hostedpb.FileContent_Error:
		if err := fileStatusError("open", p, res.Error.GetStatus(), res.Error.GetError()); err != nil {
			return nil, err
		}
		return nil, fmt.Errorf("decoding FileContent for %s: empty error result", p)
	default:
		return nil, fmt.Errorf("decoding FileContent for %s: missing result", p)
	}
}

func (f *containerFS) statRunning(ctx context.Context, taskID, p string) (*containertypes.PathStat, error) {
	cid, err := f.runningContainer(taskID)
	if err != nil {
		return nil, err
	}
	encoded, err := f.sentry.StatPath(ctx, cid, p)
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
			Mode:       layer.UnixModeToFileMode(info.GetMode()),
			Mtime:      time.Unix(info.GetMtimeSec(), info.GetMtimeNsec()),
			LinkTarget: info.GetLinkTarget(),
		}, nil
	case *hostedpb.PathStat_Error:
		if err := fileStatusError("stat", p, res.Error.GetStatus(), res.Error.GetError()); err != nil {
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
		if err := callCtx.Err(); err != nil {
			_ = unix.Close(int(writeFD))
			errCh <- err
			return
		}
		encoded, callErr := f.sentry.ArchivePath(callCtx, cid, p, writeFD)
		if callErr != nil {
			errCh <- callErr
			return
		}
		var res hostedpb.FileOpResult
		if err := proto.Unmarshal(encoded, &res); err != nil {
			errCh <- fmt.Errorf("decoding archive result: %w", err)
			return
		}
		errCh <- fileStatusError("archive", p, res.GetStatus(), res.GetError())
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

	var (
		encoded []byte
		callErr error
	)
	if callErr = ctx.Err(); callErr != nil {
		_ = unix.Close(int(readFD))
	} else {
		encoded, callErr = f.sentry.ExtractToDir(ctx, cid, p, encodedOpts, readFD)
	}
	// f.sentry.ExtractToDir (or the pre-canceled branch above) has closed readFD
	// (and Sentry closed its copy), so an early error unblocks the writer goroutine
	// with EPIPE, unless r itself is blocked. Select on ctx.Done so a stalled reader
	// cannot hang cancellation.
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
	if err := fileStatusError("extract", p, res.GetStatus(), res.GetError()); err != nil {
		return err
	}
	return copyErr
}

func fileStatusError(op, path string, status hostedpb.FileStatus, msg string) error {
	switch status {
	case hostedpb.FileStatus_FILE_STATUS_OK:
		return nil
	case hostedpb.FileStatus_FILE_STATUS_NOT_FOUND:
		return &os.PathError{Op: op, Path: path, Err: os.ErrNotExist}
	case hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT:
		return fmt.Errorf("%s: %w", msg, errdefs.ErrInvalidArgument)
	default:
		return fmt.Errorf("unexpected file operation status %v (%s)", status, msg)
	}
}
