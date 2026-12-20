//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"strings"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/overlay"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// Sources are the host directories of one container, in mount order.
type Sources struct {
	// Root is the OCI root directory, or the OCI layer directories of a
	// containerd rootfs mount. An overlay lists its writable upper layer, if
	// any, first and then the lower layers from top to bottom.
	Root    []decorfs.MountOptions
	Overlay bool
	// Binds are the OCI bind mounts in spec order.
	Binds []decorfs.MountOptions
}

// SourcesForSpec converts the OCI root, or the rootfs mount that replaces it,
// and the OCI bind mounts into decorfs inputs.
func SourcesForSpec(spec *specs.Spec, rootfs *hostedpb.Rootfs) (Sources, error) {
	if spec == nil || spec.Root == nil {
		return Sources{}, fmt.Errorf("boot: OCI root missing")
	}
	source := func(path string, readonly, directory, exclusive bool) decorfs.MountOptions {
		return decorfs.MountOptions{
			Source: path, ReadOnly: readonly, Exclusive: exclusive, RequireDirectory: directory,
			HostUDS:  spec.Annotations["dev.gvisor.flag.host-uds"],
			HostFIFO: spec.Annotations["dev.gvisor.flag.host-fifo"],
		}
	}
	var result Sources
	switch mounts := rootfs.GetMounts(); len(mounts) {
	case 0:
		if !path.IsAbs(spec.Root.Path) {
			return Sources{}, fmt.Errorf("boot: OCI root path must be absolute: %q", spec.Root.Path)
		}
		result.Root = []decorfs.MountOptions{source(spec.Root.Path, spec.Root.Readonly, true, true)}
	case 1:
		layers, overlay, err := rootLayers(mounts[0])
		if err != nil {
			return Sources{}, err
		}
		for _, layer := range layers {
			result.Root = append(result.Root, source(layer.path, layer.readonly, true, true))
		}
		result.Overlay = overlay
	default:
		return Sources{}, fmt.Errorf("boot: rootfs must be one mount, got %d", len(mounts))
	}
	for _, mount := range spec.Mounts {
		if mount.Type != "bind" {
			continue
		}
		if !path.IsAbs(mount.Source) {
			return Sources{}, fmt.Errorf("boot: bind source must be absolute: %q", mount.Source)
		}
		result.Binds = append(result.Binds, source(mount.Source, readOnly(mount.Options), false, false))
	}
	return result, nil
}

type layerSource struct {
	path     string
	readonly bool
}

// rootLayers reads the mount the containerd overlay snapshotter returns: an
// overlay of several layers, or a bind of the only one.
func rootLayers(mount *hostedpb.Mount) ([]layerSource, bool, error) {
	switch mount.GetType() {
	case "bind":
		if !path.IsAbs(mount.GetSource()) {
			return nil, false, fmt.Errorf("boot: rootfs bind source must be absolute: %q", mount.GetSource())
		}
		for _, option := range mount.GetOptions() {
			if option != "ro" && option != "rw" && option != "bind" && option != "rbind" {
				return nil, false, fmt.Errorf("boot: unsupported rootfs bind option %q", option)
			}
		}
		return []layerSource{{mount.GetSource(), readOnly(mount.GetOptions())}}, false, nil
	case "overlay":
		var upper string
		var lowers []string
		for _, option := range mount.GetOptions() {
			key, value, _ := strings.Cut(option, "=")
			switch key {
			case "lowerdir":
				lowers = strings.Split(value, ":")
			case "upperdir":
				upper = value
			case "workdir", "index", "userxattr":
				// gVisor overlay keeps no work directory or index, and the
				// layers store opaque directories under trusted.overlay.
			default:
				return nil, false, fmt.Errorf("boot: unsupported rootfs overlay option %q", option)
			}
		}
		if len(lowers) == 0 {
			return nil, false, fmt.Errorf("boot: rootfs overlay without lowerdir: %q", mount.GetOptions())
		}
		var layers []layerSource
		if upper != "" {
			layers = append(layers, layerSource{upper, false})
		}
		for _, lower := range lowers {
			layers = append(layers, layerSource{lower, true})
		}
		for _, layer := range layers {
			if !path.IsAbs(layer.path) {
				return nil, false, fmt.Errorf("boot: rootfs layer must be absolute: %q", layer.path)
			}
		}
		return layers, true, nil
	default:
		return nil, false, fmt.Errorf("boot: unsupported rootfs mount type %q", mount.GetType())
	}
}

// newRootMountNamespaceFor mounts the root sources. Data writes reach the host
// directories; independent tmpfs mounts have their own lifecycle.
func (r *Runtime) newRootMountNamespaceFor(specSources Sources, sources []*decorfs.PreparedMount) (*vfs.MountNamespace, error) {
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	// As in runsc, the immutable namespace root only anchors the actual root
	// mount. Connecting the real root accounts for it in the mount limit.
	mns, err := fs.NewMountNamespace(ctx, r.RootCreds, "rootfs", tmpfs.Name,
		&vfs.MountOptions{ReadOnly: true, Locked: true}, r.Kernel)
	if err != nil {
		return nil, err
	}
	defer mns.DecRef(ctx)
	var mount *vfs.Mount
	if specSources.Overlay {
		mount, err = r.mountLayersFor(specSources, sources)
	} else {
		// decorfs enforces the OCI host readonly policy on the pinned source.
		// Temporary VFS writability permits synthetic mountpoint creation.
		mount, err = r.mountDecorFS(sources[0], false)
	}
	if err != nil {
		return nil, err
	}
	defer mount.DecRef(ctx)
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	if err := fs.ConnectMountAt(ctx, r.RootCreds, mount, &vfs.PathOperation{Root: root, Start: root}); err != nil {
		return nil, fmt.Errorf("connect root: %w", err)
	}
	mns.IncRef()
	return mns, nil
}

func (r *Runtime) mountDecorFS(source *decorfs.PreparedMount, readonly bool) (*vfs.Mount, error) {
	mount, err := r.Kernel.VFS().MountDisconnected(r.Kernel.SupervisorContext(), r.RootCreds, "root", decorfs.Name, &vfs.MountOptions{
		ReadOnly: readonly,
		GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true, InternalData: source,
		},
	})
	if err != nil {
		return nil, fmt.Errorf("create decorfs root: %w", err)
	}
	return mount, nil
}

// layerCachedDentries is how many unreferenced overlay dentries the layered
// rootfs keeps. Without them every path resolution looks each component up in
// the upper layer and every lower layer again, each a revalidated decorfs
// lookup. A cached dentry pins one decorfs dentry, and a host FD, per layer
// that has the name; the Sentry's RLIMIT_NOFILE is 32768.
const layerCachedDentries = 4096

// mountLayers assembles the layer directories with gVisor overlay, as runsc
// does for its rootfs overlay. The App UID cannot create the character device
// whiteouts of Linux overlayfs, so the layers keep the OCI .wh. format. Only
// this Sentry changes the layers: the lower ones are immutable snapshots and
// the upper one is the container's own, so the overlay may cache dentries.
func (r *Runtime) mountLayersFor(specSources Sources, sources []*decorfs.PreparedMount) (*vfs.Mount, error) {
	ctx := r.Kernel.SupervisorContext()
	opts := overlay.FilesystemOptions{OCIWhiteouts: true, MaxCachedDentries: layerCachedDentries}
	for i, source := range sources {
		readonly := specSources.Root[i].ReadOnly
		layer, err := r.mountDecorFS(source, readonly)
		if err != nil {
			return nil, fmt.Errorf("layer %q: %w", specSources.Root[i].Source, err)
		}
		// overlay holds its own references to the layer roots.
		defer layer.DecRef(ctx)
		root := vfs.MakeVirtualDentry(layer, layer.Root())
		if i == 0 && !readonly {
			opts.UpperRoot = root
		} else {
			opts.LowerRoots = append(opts.LowerRoots, root)
		}
	}
	mount, err := r.Kernel.VFS().MountDisconnected(ctx, r.RootCreds, "rootfs", overlay.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true, InternalData: opts},
	})
	if err != nil {
		return nil, fmt.Errorf("create overlay root: %w", err)
	}
	return mount, nil
}
