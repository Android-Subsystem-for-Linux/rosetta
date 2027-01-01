//go:build linux || android

package hostdev

import (
	"path"
	"slices"
	"strings"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

const udevMountDir = "/run/udev"

// SanitizeUdevValue strips ASCII control characters and replaces spaces with
// underscores for udev database properties (e.g. ID_MODEL, ID_VENDOR).
func SanitizeUdevValue(s string) string {
	var b strings.Builder
	for _, r := range s {
		if r < 0x20 || r == 0x7f {
			continue
		}
		if r == ' ' {
			b.WriteByte('_')
		} else {
			b.WriteRune(r)
		}
	}
	return b.String()
}

func validUdevKey(key string) bool {
	return key != "" && key != "." && key != ".." && !strings.Contains(key, "/")
}

func lookupUdevTmpfsMount(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, mns *vfs.MountNamespace) (vfs.VirtualDentry, bool) {
	root := mns.Root(ctx)
	defer root.DecRef(ctx)
	vd, err := vfsObj.GetDentryAt(ctx, creds, &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse(udevMountDir),
	}, &vfs.GetDentryOptions{})
	if err != nil {
		return vfs.VirtualDentry{}, false
	}
	fsType := vd.Mount().Filesystem().FilesystemType().Name()
	isMountRoot := vd.Dentry() == vd.Mount().Root()
	if fsType != tmpfs.Name || !isMountRoot {
		vd.DecRef(ctx)
		return vfs.VirtualDentry{}, false
	}
	return vd, true
}

func openWritableUdevRoot(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, mns *vfs.MountNamespace) (vfs.VirtualDentry, func(), bool) {
	udevVD, ok := lookupUdevTmpfsMount(ctx, vfsObj, creds, mns)
	if !ok {
		return vfs.VirtualDentry{}, nil, false
	}
	tmpMnt := vfsObj.NewDisconnectedMount(
		udevVD.Mount().Filesystem(),
		udevVD.Dentry(),
		&vfs.MountOptions{ReadOnly: false},
	)
	cleanup := func() {
		tmpMnt.DecRef(ctx)
		udevVD.DecRef(ctx)
	}
	return vfs.MakeVirtualDentry(tmpMnt, tmpMnt.Root()), cleanup, true
}

func writeAtomicTmpfsFile(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, mntRoot vfs.VirtualDentry, relPath, content string) error {
	dir := path.Dir(relPath)
	if dir != "/" && dir != "." {
		if err := vfsObj.MkdirAllAt(ctx, dir, mntRoot, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
			return err
		}
	}
	tmpPath := path.Join(dir, "."+path.Base(relPath)+".tmp")
	tmpPop := &vfs.PathOperation{Root: mntRoot, Start: mntRoot, Path: fspath.Parse(tmpPath)}
	_ = vfsObj.UnlinkAt(ctx, creds, tmpPop)
	fd, err := vfsObj.OpenAt(ctx, creds, tmpPop, &vfs.OpenOptions{
		Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_EXCL | linux.O_NOFOLLOW,
		Mode:  0o644,
	})
	if err != nil {
		return err
	}
	_, writeErr := fd.Write(ctx, usermem.BytesIOSequence([]byte(content)), vfs.WriteOptions{})
	fd.DecRef(ctx)
	if writeErr != nil {
		_ = vfsObj.UnlinkAt(ctx, creds, tmpPop)
		return writeErr
	}
	dstPop := &vfs.PathOperation{Root: mntRoot, Start: mntRoot, Path: fspath.Parse(relPath)}
	if err := vfsObj.RenameAt(ctx, creds, tmpPop, dstPop, &vfs.RenameOptions{}); err != nil {
		_ = vfsObj.UnlinkAt(ctx, creds, tmpPop)
		return err
	}
	return nil
}

// SyncUdevEntry atomically writes or removes /run/udev/data/<key> and optional
// /run/udev/tags/<tag>/<key> entries in mns via a temporary writable mount.
// When /run/udev is not a mounted tmpfs in mns, it is a silent no-op.
func SyncUdevEntry(ctx context.Context, k *kernel.Kernel, creds *auth.Credentials, mns *vfs.MountNamespace, key, content string, tags []string, remove bool) {
	if k == nil || creds == nil || mns == nil || !validUdevKey(key) {
		return
	}
	if ctx == nil {
		ctx = k.SupervisorContext()
	}
	ctx = vfs.WithMountNamespace(ctx, mns)
	vfsObj := k.VFS()
	mntRoot, cleanup, ok := openWritableUdevRoot(ctx, vfsObj, creds, mns)
	if !ok {
		return
	}
	defer cleanup()

	dataRel := path.Join("/data", key)
	if remove {
		paths := make([]string, 0, 1+len(tags))
		paths = append(paths, dataRel)
		for _, tag := range tags {
			if validUdevKey(tag) {
				paths = append(paths, path.Join("/tags", tag, key))
			}
		}
		for _, p := range paths {
			err := vfsObj.UnlinkAt(ctx, creds, &vfs.PathOperation{
				Root:  mntRoot,
				Start: mntRoot,
				Path:  fspath.Parse(p),
			})
			if err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
				continue
			}
		}
		return
	}

	_ = writeAtomicTmpfsFile(ctx, vfsObj, creds, mntRoot, dataRel, content)
	for _, tag := range tags {
		if validUdevKey(tag) {
			_ = writeAtomicTmpfsFile(ctx, vfsObj, creds, mntRoot, path.Join("/tags", tag, key), "")
		}
	}
}

func collectStaleUdevNames(ctx context.Context, vfsObj *vfs.VirtualFilesystem, creds *auth.Credentials, mntRoot vfs.VirtualDentry, prefix string, desired map[string]string) ([]string, error) {
	dataPop := &vfs.PathOperation{Root: mntRoot, Start: mntRoot, Path: fspath.Parse("/data")}
	dirFD, err := vfsObj.OpenAt(ctx, creds, dataPop, &vfs.OpenOptions{
		Flags: linux.O_RDONLY | linux.O_DIRECTORY,
	})
	if err != nil {
		if linuxerr.Equals(linuxerr.ENOENT, err) {
			return nil, nil
		}
		return nil, err
	}
	defer dirFD.DecRef(ctx)

	var stale []string
	iterErr := dirFD.IterDirents(ctx, vfs.IterDirentsCallbackFunc(func(d vfs.Dirent) error {
		if d.Name == "." || d.Name == ".." || !strings.HasPrefix(d.Name, prefix) {
			return nil
		}
		if _, keep := desired[d.Name]; !keep {
			stale = append(stale, d.Name)
		}
		return nil
	}))
	if iterErr != nil {
		return nil, iterErr
	}
	return stale, nil
}

// ReconcileUdevPrefix synchronizes all /run/udev/data/<prefix>* entries in mns
// to match desired: stale entries strictly matching prefix are unlinked after
// closing the directory FD, and every desired entry is written atomically.
// Unrelated entries (such as char-device c10:224 records) are never touched.
// When /run/udev is not a mounted tmpfs in mns, it returns nil.
func ReconcileUdevPrefix(ctx context.Context, k *kernel.Kernel, creds *auth.Credentials, mns *vfs.MountNamespace, prefix string, desired map[string]string) error {
	if k == nil || creds == nil || mns == nil || prefix == "" {
		return nil
	}
	if ctx == nil {
		ctx = k.SupervisorContext()
	}
	ctx = vfs.WithMountNamespace(ctx, mns)
	vfsObj := k.VFS()
	mntRoot, cleanup, ok := openWritableUdevRoot(ctx, vfsObj, creds, mns)
	if !ok {
		return nil
	}
	defer cleanup()

	stale, err := collectStaleUdevNames(ctx, vfsObj, creds, mntRoot, prefix, desired)
	if err != nil {
		return err
	}
	for _, name := range stale {
		err := vfsObj.UnlinkAt(ctx, creds, &vfs.PathOperation{
			Root:  mntRoot,
			Start: mntRoot,
			Path:  fspath.Parse(path.Join("/data", name)),
		})
		if err != nil && !linuxerr.Equals(linuxerr.ENOENT, err) {
			return err
		}
	}

	keys := make([]string, 0, len(desired))
	for k := range desired {
		if validUdevKey(k) && strings.HasPrefix(k, prefix) {
			keys = append(keys, k)
		}
	}
	slices.Sort(keys)
	for _, key := range keys {
		if err := writeAtomicTmpfsFile(ctx, vfsObj, creds, mntRoot, path.Join("/data", key), desired[key]); err != nil {
			return err
		}
	}
	return nil
}
