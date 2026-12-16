//go:build linux || android

package boot

import (
	"archive/tar"
	"cmp"
	stdcontext "context"
	"fmt"
	"io"
	"path"
	"slices"
	"strings"
	"time"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	xattrRecordPrefix = "SCHILY.xattr."
	maxVFSSymlinkHops = 40
)

type vfsInodeID struct {
	devMajor uint32
	devMinor uint32
	ino      uint64
}

func assertDirPath(rawPath string) bool {
	return strings.HasSuffix(rawPath, "/") || rawPath == "." || strings.HasSuffix(rawPath, "/.")
}

func validGuestPath(rawPath string) bool {
	return rawPath != "" && strings.HasPrefix(rawPath, "/") && !strings.ContainsRune(rawPath, 0)
}

func fileStatusFromVFSErr(err error) hostedpb.FileStatus {
	if linuxerr.Equals(linuxerr.ENOENT, err) {
		return hostedpb.FileStatus_FILE_STATUS_NOT_FOUND
	}
	if linuxerr.Equals(linuxerr.ENOTDIR, err) ||
		linuxerr.Equals(linuxerr.EISDIR, err) ||
		linuxerr.Equals(linuxerr.EINVAL, err) ||
		linuxerr.Equals(linuxerr.EROFS, err) {
		return hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT
	}
	return hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED
}

// StatPath returns lstat-equivalent metadata for rawPath inside the running
// container's live VFS (following symlinks on intermediate segments, and on
// the final segment only when rawPath ends with "/" or "/.").
func (r *Runtime) StatPath(caller stdcontext.Context, rawPath string) (*hostedpb.PathStat, error) {
	return r.StatPathFor(caller, r.ID, rawPath)
}

func pathStatError(status hostedpb.FileStatus, msg string) *hostedpb.PathStat {
	return &hostedpb.PathStat{
		Result: &hostedpb.PathStat_Error{
			Error: &hostedpb.FileOpResult{
				Status: status,
				Error:  msg,
			},
		},
	}
}

func (r *Runtime) StatPathFor(caller stdcontext.Context, cid, rawPath string) (*hostedpb.PathStat, error) {
	if !validGuestPath(rawPath) {
		return pathStatError(
			hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
			fmt.Sprintf("invalid path %q", rawPath),
		), nil
	}
	request, finish, err := r.beginKernelIO(caller)
	if err != nil {
		return nil, err
	}
	defer finish()
	ctx := &fileReadContext{Context: r.Kernel.SupervisorContext(), request: request}
	return r.statPath(ctx, cid, rawPath)
}

func (r *Runtime) statPath(ctx context.Context, cid, rawPath string) (*hostedpb.PathStat, error) {
	mounts, err := r.containerMountNamespace(cid)
	if err != nil {
		return nil, err
	}
	defer mounts.DecRef(ctx)
	root := mounts.Root(ctx)
	defer root.DecRef(ctx)
	ctx = vfs.WithRoot(vfs.WithMountNamespace(ctx, mounts), root)

	assertDir := assertDirPath(rawPath)
	clean := path.Clean(rawPath)
	vfsObj := r.Kernel.VFS()
	st, err := vfsObj.StatAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:               root,
		Start:              root,
		Path:               fspath.Parse(clean),
		FollowFinalSymlink: assertDir,
	}, &vfs.StatOptions{Mask: linux.STATX_BASIC_STATS})
	if err != nil {
		if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
			return pathStatError(status, err.Error()), nil
		}
		return nil, fmt.Errorf("boot: stat %q: %w", rawPath, err)
	}
	if assertDir && st.Mode&linux.S_IFMT != linux.S_IFDIR {
		return pathStatError(
			hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
			fmt.Sprintf("%q is not a directory", rawPath),
		), nil
	}
	var linkTarget string
	if st.Mode&linux.S_IFMT == linux.S_IFLNK {
		linkTarget, err = r.resolveLinkTargetVFS(ctx, root, clean)
		if err != nil {
			return nil, fmt.Errorf("boot: readlink %q: %w", rawPath, err)
		}
	}
	return &hostedpb.PathStat{
		Result: &hostedpb.PathStat_Stat{
			Stat: &hostedpb.PathStat_Info{
				Name:       path.Base(rawPath),
				Size:       int64(st.Size),
				Mode:       uint32(st.Mode),
				MtimeSec:   st.Mtime.Sec,
				MtimeNsec:  int64(st.Mtime.Nsec),
				LinkTarget: linkTarget,
			},
		},
	}, nil
}

// resolveLinkTargetVFS resolves symlinks within the container root, matching
// symlink.FollowSymlinkInScope (including broken final targets).
func (r *Runtime) resolveLinkTargetVFS(ctx context.Context, root vfs.VirtualDentry, startPath string) (string, error) {
	vfsObj := r.Kernel.VFS()
	parts := splitGuestSegments(startPath)
	curPath := "/"
	linksLeft := maxVFSSymlinkHops

	for len(parts) > 0 {
		seg := parts[0]
		parts = parts[1:]
		if seg == "" || seg == "." {
			continue
		}
		if seg == ".." {
			curPath = path.Dir(curPath)
			continue
		}
		nextPath := path.Join(curPath, seg)
		pop := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(nextPath)}
		st, err := vfsObj.StatAt(ctx, r.RootCreds, pop, &vfs.StatOptions{Mask: linux.STATX_TYPE})
		if linuxerr.Equals(linuxerr.ENOENT, err) || linuxerr.Equals(linuxerr.ENOTDIR, err) {
			curPath = nextPath
			for _, rem := range parts {
				switch rem {
				case "", ".":
				case "..":
					curPath = path.Dir(curPath)
				default:
					curPath = path.Join(curPath, rem)
				}
			}
			return curPath, nil
		}
		if err != nil {
			return "", err
		}
		if st.Mode&linux.S_IFMT == linux.S_IFLNK {
			if linksLeft <= 0 {
				return "", linuxerr.ELOOP
			}
			linksLeft--
			target, err := vfsObj.ReadlinkAt(ctx, r.RootCreds, pop)
			if err != nil {
				return "", err
			}
			if strings.HasPrefix(target, "/") {
				curPath = "/"
			}
			parts = append(splitGuestSegments(target), parts...)
			continue
		}
		curPath = nextPath
	}
	return curPath, nil
}

// ArchivePath streams an uncompressed tar archive of rawPath from the live
// container VFS to w, following docker cp archive semantics.
func (r *Runtime) ArchivePath(caller stdcontext.Context, rawPath string, w io.Writer) (*hostedpb.FileOpResult, error) {
	return r.ArchivePathFor(caller, r.ID, rawPath, w)
}

func (r *Runtime) ArchivePathFor(caller stdcontext.Context, cid, rawPath string, w io.Writer) (*hostedpb.FileOpResult, error) {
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
	return r.archivePath(ctx, cid, rawPath, w)
}

func (r *Runtime) archivePath(ctx context.Context, cid, rawPath string, w io.Writer) (*hostedpb.FileOpResult, error) {
	mounts, err := r.containerMountNamespace(cid)
	if err != nil {
		return nil, err
	}
	defer mounts.DecRef(ctx)
	root := mounts.Root(ctx)
	defer root.DecRef(ctx)
	ctx = vfs.WithRoot(vfs.WithMountNamespace(ctx, mounts), root)

	assertDir := assertDirPath(rawPath)
	clean := path.Clean(rawPath)
	vfsObj := r.Kernel.VFS()
	st, err := vfsObj.StatAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:               root,
		Start:              root,
		Path:               fspath.Parse(clean),
		FollowFinalSymlink: assertDir,
	}, &vfs.StatOptions{Mask: linux.STATX_BASIC_STATS})
	if err != nil {
		if status := fileStatusFromVFSErr(err); status != hostedpb.FileStatus_FILE_STATUS_UNSPECIFIED {
			return &hostedpb.FileOpResult{Status: status, Error: err.Error()}, nil
		}
		return nil, fmt.Errorf("boot: archive stat %q: %w", rawPath, err)
	}
	if assertDir && st.Mode&linux.S_IFMT != linux.S_IFDIR {
		return &hostedpb.FileOpResult{
			Status: hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
			Error:  fmt.Sprintf("%q is not a directory", rawPath),
		}, nil
	}

	tw := tar.NewWriter(w)
	arch := &vfsArchiver{
		r:      r,
		ctx:    ctx,
		vfsObj: vfsObj,
		root:   root,
		tw:     tw,
		links:  make(map[vfsInodeID]string),
	}

	base := path.Base(rawPath)
	var writeErr error
	switch {
	case st.Mode&linux.S_IFMT != linux.S_IFDIR:
		writeErr = arch.writeEntry(clean, base, &st, assertDir)
	case base == "/" || base == ".":
		writeErr = arch.walkDir(clean, "")
	default:
		if writeErr = arch.writeHeader(clean, base+"/", &st, tar.TypeDir, "", 0, assertDir); writeErr == nil {
			writeErr = arch.walkDir(clean, base)
		}
	}
	closeErr := tw.Close()
	if writeErr != nil {
		return nil, fmt.Errorf("boot: archive %q: %w", rawPath, writeErr)
	}
	if closeErr != nil {
		return nil, fmt.Errorf("boot: archive %q close: %w", rawPath, closeErr)
	}
	return &hostedpb.FileOpResult{Status: hostedpb.FileStatus_FILE_STATUS_OK}, nil
}

type vfsArchiver struct {
	r      *Runtime
	ctx    context.Context
	vfsObj *vfs.VirtualFilesystem
	root   vfs.VirtualDentry
	tw     *tar.Writer
	links  map[vfsInodeID]string
}

func (a *vfsArchiver) walkDir(guestDir, prefix string) error {
	fd, err := a.vfsObj.OpenAt(a.ctx, a.r.RootCreds, &vfs.PathOperation{
		Root:               a.root,
		Start:              a.root,
		Path:               fspath.Parse(guestDir),
		FollowFinalSymlink: true,
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
	if err != nil {
		return err
	}
	var names []string
	iterErr := fd.IterDirents(a.ctx, vfs.IterDirentsCallbackFunc(func(d vfs.Dirent) error {
		if d.Name != "." && d.Name != ".." {
			names = append(names, d.Name)
		}
		return nil
	}))
	fd.DecRef(a.ctx)
	if iterErr != nil {
		return iterErr
	}
	slices.SortFunc(names, cmp.Compare)

	for _, name := range names {
		childPath := path.Join(guestDir, name)
		st, err := a.vfsObj.StatAt(a.ctx, a.r.RootCreds, &vfs.PathOperation{
			Root:  a.root,
			Start: a.root,
			Path:  fspath.Parse(childPath),
		}, &vfs.StatOptions{Mask: linux.STATX_BASIC_STATS})
		if linuxerr.Equals(linuxerr.ENOENT, err) {
			continue
		}
		if err != nil {
			return fmt.Errorf("%s: %w", childPath, err)
		}
		rel := name
		if prefix != "" {
			rel = prefix + "/" + name
		}
		if err := a.writeEntry(childPath, rel, &st, false); err != nil {
			return fmt.Errorf("%s: %w", childPath, err)
		}
	}
	return nil
}

func (a *vfsArchiver) writeEntry(guestPath, rel string, st *linux.Statx, follow bool) error {
	fileType := st.Mode & linux.S_IFMT
	switch fileType {
	case linux.S_IFSOCK:
		return nil
	case linux.S_IFDIR:
		if err := a.writeHeader(guestPath, rel+"/", st, tar.TypeDir, "", 0, follow); err != nil {
			return err
		}
		return a.walkDir(guestPath, rel)
	case linux.S_IFLNK:
		target, err := a.vfsObj.ReadlinkAt(a.ctx, a.r.RootCreds, &vfs.PathOperation{
			Root:  a.root,
			Start: a.root,
			Path:  fspath.Parse(guestPath),
		})
		if err != nil {
			return err
		}
		return a.writeHeader(guestPath, rel, st, tar.TypeSymlink, target, 0, false)
	case linux.S_IFREG:
		if linked, err := a.writeHardlinkIfSeen(st, rel); linked || err != nil {
			return err
		}
		return a.writeRegular(guestPath, rel, st, follow)
	case linux.S_IFIFO:
		if linked, err := a.writeHardlinkIfSeen(st, rel); linked || err != nil {
			return err
		}
		return a.writeHeader(guestPath, rel, st, tar.TypeFifo, "", 0, follow)
	case linux.S_IFCHR, linux.S_IFBLK:
		if linked, err := a.writeHardlinkIfSeen(st, rel); linked || err != nil {
			return err
		}
		tf := byte(tar.TypeChar)
		if fileType == linux.S_IFBLK {
			tf = tar.TypeBlock
		}
		return a.writeHeader(guestPath, rel, st, tf, "", 0, follow)
	default:
		return fmt.Errorf("unsupported file mode %#o", st.Mode)
	}
}

func (a *vfsArchiver) writeHeader(guestPath, name string, st *linux.Statx, typeflag byte, linkname string, size int64, follow bool) error {
	paxRecords := a.readXattrs(guestPath, follow)
	mode := int64(st.Mode & 0o7777)
	if typeflag == tar.TypeSymlink {
		mode = 0o777
	}
	hdr := &tar.Header{
		Name:       name,
		Typeflag:   typeflag,
		Linkname:   linkname,
		Size:       size,
		Mode:       mode,
		Uid:        int(st.UID),
		Gid:        int(st.GID),
		ModTime:    time.Unix(st.Mtime.Sec, int64(st.Mtime.Nsec)).UTC(),
		AccessTime: time.Unix(st.Atime.Sec, int64(st.Atime.Nsec)).UTC(),
		Devmajor:   int64(st.RdevMajor),
		Devminor:   int64(st.RdevMinor),
		Format:     tar.FormatPAX,
		PAXRecords: paxRecords,
	}
	return a.tw.WriteHeader(hdr)
}

func (a *vfsArchiver) readXattrs(guestPath string, follow bool) map[string]string {
	pop := &vfs.PathOperation{
		Root:               a.root,
		Start:              a.root,
		Path:               fspath.Parse(guestPath),
		FollowFinalSymlink: follow,
	}
	names, err := a.vfsObj.ListXattrAt(a.ctx, a.r.RootCreds, pop, 0)
	if err != nil || len(names) == 0 {
		return nil
	}
	var records map[string]string
	for _, name := range names {
		val, err := a.vfsObj.GetXattrAt(a.ctx, a.r.RootCreds, pop, &vfs.GetXattrOptions{Name: name})
		if err != nil {
			continue
		}
		if records == nil {
			records = make(map[string]string)
		}
		records[xattrRecordPrefix+name] = val
	}
	return records
}

func (a *vfsArchiver) writeRegular(guestPath, rel string, st *linux.Statx, follow bool) error {
	size := int64(st.Size)
	if size == 0 {
		return a.writeHeader(guestPath, rel, st, tar.TypeReg, "", 0, follow)
	}
	fd, err := a.vfsObj.OpenAt(a.ctx, a.r.RootCreds, &vfs.PathOperation{
		Root:               a.root,
		Start:              a.root,
		Path:               fspath.Parse(guestPath),
		FollowFinalSymlink: follow,
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_NONBLOCK})
	if err != nil {
		return err
	}
	defer fd.DecRef(a.ctx)
	if err := a.writeHeader(guestPath, rel, st, tar.TypeReg, "", size, follow); err != nil {
		return err
	}
	reader := &guestFileReader{context: a.ctx, file: fd}
	_, err = io.CopyN(a.tw, reader, size)
	return err
}

func (a *vfsArchiver) writeHardlinkIfSeen(st *linux.Statx, rel string) (bool, error) {
	if st.Nlink <= 1 {
		return false, nil
	}
	id := vfsInodeID{devMajor: st.DevMajor, devMinor: st.DevMinor, ino: st.Ino}
	if first, seen := a.links[id]; seen {
		hdr := &tar.Header{
			Name:       rel,
			Typeflag:   tar.TypeLink,
			Linkname:   first,
			Mode:       int64(st.Mode & 0o7777),
			Uid:        int(st.UID),
			Gid:        int(st.GID),
			ModTime:    time.Unix(st.Mtime.Sec, int64(st.Mtime.Nsec)).UTC(),
			AccessTime: time.Unix(st.Atime.Sec, int64(st.Atime.Nsec)).UTC(),
			Format:     tar.FormatPAX,
		}
		return true, a.tw.WriteHeader(hdr)
	}
	a.links[id] = rel
	return false, nil
}

func splitGuestSegments(p string) []string {
	raw := strings.Split(p, "/")
	out := make([]string, 0, len(raw))
	for _, s := range raw {
		if s != "" && s != "." {
			out = append(out, s)
		}
	}
	return out
}

func writeAllVFS(ctx context.Context, fd *vfs.FileDescription, r io.Reader) error {
	buf := make([]byte, 32*1024)
	for {
		n, readErr := r.Read(buf)
		if n > 0 {
			written := 0
			for written < n {
				w, err := fd.Write(ctx, usermem.BytesIOSequence(buf[written:n]), vfs.WriteOptions{})
				if err != nil {
					return err
				}
				if w == 0 {
					return io.ErrShortWrite
				}
				written += int(w)
			}
		}
		if readErr == io.EOF {
			return nil
		}
		if readErr != nil {
			return readErr
		}
	}
}
