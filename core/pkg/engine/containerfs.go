package engine

import (
	"context"
	"fmt"
	"io"
	"os"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/engine/internal/layer"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/decorfs"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/containerd/errdefs"
	"github.com/moby/go-archive"
	containertypes "github.com/moby/moby/api/types/container"
	"github.com/moby/moby/v2/daemon/snapshotter"
)

// containerFS implements moby's Android snapshotter.ContainerFS hook over the
// container's snapshot layer directories (via layer.View and decorfs).
type containerFS struct {
	host *decorfs.Host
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

func (f *containerFS) StatPath(_ context.Context, containerID string, running bool, rootfs []mount.Mount, mounts []snapshotter.BindMount, p string) (*containertypes.PathStat, error) {
	if running {
		return nil, fmt.Errorf("cp on running container %s: %w", containerID, errdefs.ErrNotImplemented)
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

func (f *containerFS) ArchivePath(_ context.Context, containerID string, running bool, rootfs []mount.Mount, mounts []snapshotter.BindMount, p string, w io.Writer) error {
	if running {
		return fmt.Errorf("cp on running container %s: %w", containerID, errdefs.ErrNotImplemented)
	}
	v, err := f.openView(rootfs, mounts)
	if err != nil {
		return err
	}
	defer v.Close()
	return v.ArchivePath(p, w)
}

func (f *containerFS) ExtractToDir(_ context.Context, containerID string, running bool, rootfs []mount.Mount, mounts []snapshotter.BindMount, readonlyRootfs bool, p string, opts snapshotter.ExtractOptions, r io.Reader) error {
	if running {
		return fmt.Errorf("cp on running container %s: %w", containerID, errdefs.ErrNotImplemented)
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
