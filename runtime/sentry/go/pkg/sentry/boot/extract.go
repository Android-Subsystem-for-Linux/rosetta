//go:build linux || android

package boot

import (
	"archive/tar"
	stdcontext "context"
	"fmt"
	"io"
	"path"
	"slices"
	"strings"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// ExtractToDir unpacks an uncompressed tar stream from r into rawPath inside
// the running container's live VFS, keeping overlay caches coherent.
func (r *Runtime) ExtractToDir(caller stdcontext.Context, rawPath string, opts *hostedpb.ExtractOptions, rd io.Reader) (*hostedpb.FileOpResult, error) {
	return r.ExtractToDirFor(caller, r.ID, rawPath, opts, rd)
}

func (r *Runtime) ExtractToDirFor(caller stdcontext.Context, cid, rawPath string, opts *hostedpb.ExtractOptions, rd io.Reader) (*hostedpb.FileOpResult, error) {
	if !validGuestPath(rawPath) {
		return &hostedpb.FileOpResult{
			Status: hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
			Error:  fmt.Sprintf("invalid path %q", rawPath),
		}, nil
	}
	request, finish, err := r.beginKernelIO(caller)
	if err != nil {
		return nil, err
	}
	defer finish()
	ctx := &fileReadContext{Context: r.Kernel.SupervisorContext(), request: request}
	return r.extractToDir(ctx, cid, rawPath, opts, rd)
}

func (r *Runtime) extractToDir(ctx context.Context, cid, rawPath string, opts *hostedpb.ExtractOptions, rd io.Reader) (*hostedpb.FileOpResult, error) {
	mounts, err := r.containerMountNamespace(cid)
	if err != nil {
		return nil, err
	}
	defer mounts.DecRef(ctx)
	root := mounts.Root(ctx)
	defer root.DecRef(ctx)
	ctx = vfs.WithRoot(vfs.WithMountNamespace(ctx, mounts), root)

	vfsObj := r.Kernel.VFS()
	cleanDest := path.Clean(rawPath)
	destCanon, err := r.resolveLinkTargetVFS(ctx, root, cleanDest)
	if err != nil {
		if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
			return &hostedpb.FileOpResult{Status: status, Error: err.Error()}, nil
		}
		return nil, fmt.Errorf("boot: resolve %q: %w", rawPath, err)
	}

	destPop := &vfs.PathOperation{
		Root:               root,
		Start:              root,
		Path:               fspath.Parse(destCanon),
		FollowFinalSymlink: true,
	}
	destVD, err := vfsObj.GetDentryAt(ctx, r.RootCreds, destPop, &vfs.GetDentryOptions{CheckSearchable: true})
	if err != nil {
		if linuxerr.Equals(linuxerr.ENOTDIR, err) {
			return &hostedpb.FileOpResult{
				Status: hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
				Error:  "extraction point is not a directory",
			}, nil
		}
		if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
			return &hostedpb.FileOpResult{Status: status, Error: err.Error()}, nil
		}
		return nil, fmt.Errorf("boot: lookup %q: %w", rawPath, err)
	}
	defer destVD.DecRef(ctx)
	if destVD.Mount().ReadOnly() {
		return &hostedpb.FileOpResult{
			Status: hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
			Error:  "extraction destination is marked read-only",
		}, nil
	}

	// Confine all path lookups and symlink traversals strictly beneath destVD.
	ex := &vfsExtractor{
		r:        r,
		ctx:      vfs.WithRoot(ctx, destVD),
		vfsObj:   vfsObj,
		destRoot: destVD,
		opts:     opts,
	}
	tr := tar.NewReader(rd)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			return nil, fmt.Errorf("boot: reading tar for %q: %w", rawPath, err)
		}
		if res, err := ex.extractEntry(hdr, tr); err != nil || res != nil {
			return res, err
		}
	}
	if err := ex.finishDirs(); err != nil {
		if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
			return &hostedpb.FileOpResult{Status: status, Error: err.Error()}, nil
		}
		return nil, fmt.Errorf("boot: finalizing extracted directories in %q: %w", rawPath, err)
	}
	return &hostedpb.FileOpResult{Status: hostedpb.FileStatus_FILE_STATUS_OK}, nil
}

type deferredVFSDir struct {
	guestPath string
	hdr       *tar.Header
}

type vfsExtractor struct {
	r        *Runtime
	ctx      context.Context
	vfsObj   *vfs.VirtualFilesystem
	destRoot vfs.VirtualDentry
	opts     *hostedpb.ExtractOptions
	dirs     []deferredVFSDir
}

func (e *vfsExtractor) extractEntry(hdr *tar.Header, r io.Reader) (*hostedpb.FileOpResult, error) {
	if hdr.Typeflag == tar.TypeXGlobalHeader || hdr.Typeflag == tar.TypeChar || hdr.Typeflag == tar.TypeBlock {
		return nil, nil
	}
	rel := strings.TrimPrefix(path.Clean("/"+hdr.Name), "/")
	if rel == "" {
		return nil, nil
	}
	targetPath := "/" + rel
	parentPath := path.Dir(targetPath)
	if parentPath != "/" {
		if err := e.vfsObj.MkdirAllAt(e.ctx, parentPath, e.destRoot, e.r.RootCreds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
			return classifyExtractErr(hdr.Name, err)
		}
	}

	pop := &vfs.PathOperation{Root: e.destRoot, Start: e.destRoot, Path: fspath.Parse(targetPath)}
	existing, statErr := e.vfsObj.StatAt(e.ctx, e.r.RootCreds, pop, &vfs.StatOptions{Mask: linux.STATX_TYPE})
	existed := statErr == nil
	if statErr != nil && !linuxerr.Equals(linuxerr.ENOENT, statErr) {
		return classifyExtractErr(hdr.Name, statErr)
	}
	existingIsDir := existed && existing.Mode&linux.S_IFMT == linux.S_IFDIR
	isNewDir := hdr.Typeflag == tar.TypeDir

	if existed && existingIsDir != isNewDir && !e.opts.GetAllowOverwriteDirWithFile() {
		return &hostedpb.FileOpResult{
			Status: hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
			Error:  fmt.Sprintf("cannot overwrite %q with mismatched file type", targetPath),
		}, nil
	}

	uid, gid := e.resolveOwner(hdr)
	if isNewDir && existed && existingIsDir {
		if err := e.setOwnerAndXattrs(pop, hdr, uid, gid); err != nil {
			return classifyExtractErr(hdr.Name, err)
		}
		h := *hdr
		e.dirs = append(e.dirs, deferredVFSDir{guestPath: targetPath, hdr: &h})
		return nil, nil
	}

	if existed {
		if err := e.removeAll(targetPath, existingIsDir); err != nil {
			return classifyExtractErr(hdr.Name, err)
		}
	}
	if err := e.createEntry(pop, targetPath, hdr, uid, gid, r); err != nil {
		return classifyExtractErr(hdr.Name, err)
	}
	return nil, nil
}

func (e *vfsExtractor) createEntry(pop *vfs.PathOperation, targetPath string, hdr *tar.Header, uid, gid uint32, r io.Reader) error {
	switch hdr.Typeflag {
	case tar.TypeDir:
		if err := e.vfsObj.MkdirAt(e.ctx, e.r.RootCreds, pop, &vfs.MkdirOptions{Mode: 0o700}); err != nil {
			return err
		}
		if err := e.setOwnerAndXattrs(pop, hdr, uid, gid); err != nil {
			return err
		}
		h := *hdr
		e.dirs = append(e.dirs, deferredVFSDir{guestPath: targetPath, hdr: &h})
		return nil
	case tar.TypeReg:
		fd, err := e.vfsObj.OpenAt(e.ctx, e.r.RootCreds, pop, &vfs.OpenOptions{
			Flags: linux.O_WRONLY | linux.O_CREAT | linux.O_EXCL,
			Mode:  0o600,
		})
		if err != nil {
			return err
		}
		writeErr := writeAllVFS(e.ctx, fd, r)
		fd.DecRef(e.ctx)
		if writeErr != nil {
			return writeErr
		}
	case tar.TypeSymlink:
		if err := e.vfsObj.SymlinkAt(e.ctx, e.r.RootCreds, pop, hdr.Linkname); err != nil {
			return err
		}
	case tar.TypeLink:
		linkTarget := "/" + strings.TrimPrefix(path.Clean("/"+hdr.Linkname), "/")
		targetPop := &vfs.PathOperation{Root: e.destRoot, Start: e.destRoot, Path: fspath.Parse(linkTarget)}
		return e.vfsObj.LinkAt(e.ctx, e.r.RootCreds, targetPop, pop)
	case tar.TypeFifo:
		perm := linux.FileMode(hdr.Mode & 0o7777)
		if err := e.vfsObj.MknodAt(e.ctx, e.r.RootCreds, pop, &vfs.MknodOptions{Mode: linux.ModeNamedPipe | perm}); err != nil {
			return err
		}
	default:
		return fmt.Errorf("unsupported tar type %q", hdr.Typeflag)
	}
	if err := e.setOwnerAndXattrs(pop, hdr, uid, gid); err != nil {
		return err
	}
	return e.setModeAndTimes(pop, hdr)
}

func (e *vfsExtractor) resolveOwner(hdr *tar.Header) (uint32, uint32) {
	if owner := e.opts.GetChown(); owner != nil {
		return owner.GetUid(), owner.GetGid()
	}
	return uint32(hdr.Uid), uint32(hdr.Gid)
}

func (e *vfsExtractor) setOwnerAndXattrs(pop *vfs.PathOperation, hdr *tar.Header, uid, gid uint32) error {
	if err := e.vfsObj.SetStatAt(e.ctx, e.r.RootCreds, pop, &vfs.SetStatOptions{
		Stat: linux.Statx{
			Mask: linux.STATX_UID | linux.STATX_GID,
			UID:  uid,
			GID:  gid,
		},
	}); err != nil {
		return err
	}
	for k, v := range hdr.PAXRecords {
		name, ok := strings.CutPrefix(k, xattrRecordPrefix)
		if !ok {
			continue
		}
		if err := e.vfsObj.SetXattrAt(e.ctx, e.r.RootCreds, pop, &vfs.SetXattrOptions{Name: name, Value: v}); err != nil && !linuxerr.Equals(linuxerr.EOPNOTSUPP, err) {
			return err
		}
	}
	return nil
}

func (e *vfsExtractor) setModeAndTimes(pop *vfs.PathOperation, hdr *tar.Header) error {
	stat := linux.Statx{Mask: linux.STATX_ATIME | linux.STATX_MTIME}
	if hdr.Typeflag != tar.TypeSymlink {
		stat.Mask |= linux.STATX_MODE
		stat.Mode = uint16(hdr.Mode & 0o7777)
	}
	atime := hdr.AccessTime
	if atime.IsZero() {
		atime = hdr.ModTime
	}
	stat.Atime = linux.StatxTimestamp{Sec: atime.Unix(), Nsec: uint32(atime.Nanosecond())}
	stat.Mtime = linux.StatxTimestamp{Sec: hdr.ModTime.Unix(), Nsec: uint32(hdr.ModTime.Nanosecond())}
	return e.vfsObj.SetStatAt(e.ctx, e.r.RootCreds, pop, &vfs.SetStatOptions{Stat: stat})
}

func (e *vfsExtractor) removeAll(guestPath string, isDir bool) error {
	pop := &vfs.PathOperation{Root: e.destRoot, Start: e.destRoot, Path: fspath.Parse(guestPath)}
	if !isDir {
		return e.vfsObj.UnlinkAt(e.ctx, e.r.RootCreds, pop)
	}
	fd, err := e.vfsObj.OpenAt(e.ctx, e.r.RootCreds, pop, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
	if err != nil {
		return err
	}
	type childEntry struct {
		name string
		typ  uint8
	}
	var children []childEntry
	iterErr := fd.IterDirents(e.ctx, vfs.IterDirentsCallbackFunc(func(d vfs.Dirent) error {
		if d.Name != "." && d.Name != ".." {
			children = append(children, childEntry{name: d.Name, typ: d.Type})
		}
		return nil
	}))
	fd.DecRef(e.ctx)
	if iterErr != nil {
		return iterErr
	}
	for _, ch := range children {
		childPath := path.Join(guestPath, ch.name)
		childIsDir := ch.typ == linux.DT_DIR
		if ch.typ == linux.DT_UNKNOWN {
			childPop := &vfs.PathOperation{Root: e.destRoot, Start: e.destRoot, Path: fspath.Parse(childPath)}
			st, err := e.vfsObj.StatAt(e.ctx, e.r.RootCreds, childPop, &vfs.StatOptions{Mask: linux.STATX_TYPE})
			if err != nil {
				return err
			}
			childIsDir = st.Mode&linux.S_IFMT == linux.S_IFDIR
		}
		if err := e.removeAll(childPath, childIsDir); err != nil {
			return err
		}
	}
	return e.vfsObj.RmdirAt(e.ctx, e.r.RootCreds, pop)
}

func (e *vfsExtractor) finishDirs() error {
	for _, d := range slices.Backward(e.dirs) {
		pop := &vfs.PathOperation{Root: e.destRoot, Start: e.destRoot, Path: fspath.Parse(d.guestPath)}
		if err := e.setModeAndTimes(pop, d.hdr); err != nil {
			return err
		}
	}
	return nil
}

func classifyExtractErr(name string, err error) (*hostedpb.FileOpResult, error) {
	if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
		return &hostedpb.FileOpResult{Status: status, Error: fmt.Sprintf("%s: %s", name, err.Error())}, nil
	}
	return nil, fmt.Errorf("boot: extracting %q: %w", name, err)
}
