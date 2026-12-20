package engine

import (
	"context"
	"errors"
	"os"
	"path/filepath"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/fsimpl/decorfs"
	"github.com/containerd/containerd/v2/core/snapshots"
	"github.com/containerd/containerd/v2/core/snapshots/storage"
	"github.com/containerd/containerd/v2/plugins"
	"github.com/containerd/containerd/v2/plugins/snapshots/overlay"
	"github.com/containerd/log"
	"github.com/containerd/platforms"
	"github.com/containerd/plugin"
	"github.com/containerd/plugin/registry"
)

// layerSnapshotter is containerd's overlayfs snapshotter, whose cleanup
// removes the directories of removed snapshots through decorfs instead of
// os.RemoveAll. Layer directories keep the modes of the image's directories,
// and without CAP_DAC_OVERRIDE the app cannot empty a read-only one; decorfs
// adds the missing owner permissions and releases the objects of emulated
// hardlinks.
type layerSnapshotter struct {
	snapshots.Snapshotter
	ms        *storage.MetaStore
	snapshots string
	host      *decorfs.Host
}

// registerSnapshotter registers the snapshotter under the ID of the upstream
// overlayfs plugin, with the same layout and asynchronous removal.
func registerSnapshotter(host *decorfs.Host) {
	registry.Register(&plugin.Registration{
		Type: plugins.SnapshotPlugin,
		ID:   "overlayfs",
		InitFn: func(ic *plugin.InitContext) (any, error) {
			ic.Meta.Platforms = append(ic.Meta.Platforms, platforms.DefaultSpec())
			root := ic.Properties[plugins.PropertyRootDir]
			ic.Meta.Exports[plugins.SnapshotterRootDir] = root
			if err := os.MkdirAll(root, 0o700); err != nil {
				return nil, err
			}
			ms, err := storage.NewMetaStore(filepath.Join(root, "metadata.db"))
			if err != nil {
				return nil, err
			}
			sn, err := overlay.NewSnapshotter(root, overlay.AsynchronousRemove, overlay.WithMetaStore(ms))
			if err != nil {
				return nil, errors.Join(err, ms.Close())
			}
			return &layerSnapshotter{Snapshotter: sn, ms: ms, snapshots: filepath.Join(root, "snapshots"), host: host}, nil
		},
	})
}

// Cleanup removes the snapshot directories that the metadata no longer names,
// as the overlayfs snapshotter does.
func (s *layerSnapshotter) Cleanup(ctx context.Context) error {
	var removed []string
	// The write transaction keeps snapshots from being created during the scan.
	if err := s.ms.WithTransaction(ctx, true, func(ctx context.Context) error {
		ids, err := storage.IDMap(ctx)
		if err != nil {
			return err
		}
		entries, err := os.ReadDir(s.snapshots)
		if err != nil {
			return err
		}
		for _, entry := range entries {
			if _, ok := ids[entry.Name()]; !ok {
				removed = append(removed, entry.Name())
			}
		}
		return nil
	}); err != nil {
		return err
	}
	if len(removed) == 0 {
		return nil
	}
	dir, err := s.host.Resolve(s.snapshots, false)
	if err != nil {
		return err
	}
	defer dir.Close()
	for _, name := range removed {
		if err := dir.RemoveAll(name); err != nil {
			log.G(ctx).WithError(err).WithField("path", filepath.Join(s.snapshots, name)).Warn("failed to remove directory")
		}
	}
	return nil
}
