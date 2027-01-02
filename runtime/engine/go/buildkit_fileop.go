package engine

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	gofs "io/fs"
	"os"
	"path"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/engine/go/internal/layer"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/moby/buildkit/cache/contenthash"
	cacheutil "github.com/moby/buildkit/cache/util"
	bkfile "github.com/moby/buildkit/solver/llbsolver/file"
	"github.com/moby/buildkit/solver/llbsolver/ops/fileoptypes"
	"github.com/moby/buildkit/solver/pb"
	"github.com/moby/patternmatcher"
	"github.com/moby/sys/user"
	"github.com/tonistiigi/fsutil"
	fstypes "github.com/tonistiigi/fsutil/types"
	"golang.org/x/sys/unix"
)

// buildkitFS backs BuildKit's FileOp actions, content-based cache hashing, and
// gateway file reads through layer.View + decorfs without host mount(2).
type buildkitFS struct {
	host *decorfs.Host
}

var (
	_ fileoptypes.Backend   = (*buildkitFS)(nil)
	_ cacheutil.MountReader = (*buildkitFS)(nil)
)

func (b *buildkitFS) openMountView(m fileoptypes.Mount, writable bool) (*layer.View, func(), error) {
	fm, ok := m.(*bkfile.Mount)
	if !ok {
		return nil, nil, fmt.Errorf("unexpected buildkit fileop mount %T", m)
	}
	mounts, release, err := fm.Mountable().Mount()
	if err != nil {
		return nil, nil, err
	}
	layers, err := mountLayers(mounts)
	if err != nil {
		_ = release()
		return nil, nil, err
	}
	v, err := layer.OpenView(b.host, layers, writable, nil)
	if err != nil {
		_ = release()
		return nil, nil, err
	}
	return v, func() {
		v.Close()
		_ = release()
	}, nil
}

func (b *buildkitFS) openRawView(mounts []mount.Mount) (*layer.View, error) {
	layers, err := mountLayers(mounts)
	if err != nil {
		return nil, err
	}
	return layer.OpenView(b.host, layers, false, nil)
}

func (b *buildkitFS) resolveChown(chopt *pb.ChownOpt, userMnt, groupMnt fileoptypes.Mount) (*layer.Owner, error) {
	if chopt == nil {
		return nil, nil
	}
	var out layer.Owner
	if chopt.User != nil {
		switch u := chopt.User.User.(type) {
		case *pb.UserOpt_ByName:
			if userMnt == nil {
				return nil, errors.New("missing user mount for named owner lookup")
			}
			uid, gid, found, err := b.lookupPasswd(userMnt, u.ByName.Name)
			if err != nil {
				return nil, err
			}
			if found {
				out.UID, out.GID = uid, gid
			}
		case *pb.UserOpt_ByID:
			out.UID = u.ByID
			out.GID = u.ByID
		}
	}
	if chopt.Group != nil {
		switch g := chopt.Group.User.(type) {
		case *pb.UserOpt_ByName:
			if groupMnt == nil {
				return nil, errors.New("missing group mount for named group lookup")
			}
			gid, found, err := b.lookupGroup(groupMnt, g.ByName.Name)
			if err != nil {
				return nil, err
			}
			if found {
				out.GID = gid
			}
		case *pb.UserOpt_ByID:
			out.GID = g.ByID
		}
	}
	return &out, nil
}

func (b *buildkitFS) lookupPasswd(m fileoptypes.Mount, name string) (uint32, uint32, bool, error) {
	v, done, err := b.openMountView(m, false)
	if err != nil {
		return 0, 0, false, err
	}
	defer done()
	raw, err := v.ReadFile("/etc/passwd")
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
		return 0, 0, false, nil
	}
	if err != nil {
		return 0, 0, false, err
	}
	users, err := user.ParsePasswdFilter(bytes.NewReader(raw), func(u user.User) bool {
		return u.Name == name
	})
	if err != nil {
		return 0, 0, false, err
	}
	if len(users) == 0 {
		return 0, 0, false, nil
	}
	return uint32(users[0].Uid), uint32(users[0].Gid), true, nil
}

func (b *buildkitFS) lookupGroup(m fileoptypes.Mount, name string) (uint32, bool, error) {
	v, done, err := b.openMountView(m, false)
	if err != nil {
		return 0, false, err
	}
	defer done()
	raw, err := v.ReadFile("/etc/group")
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
		return 0, false, nil
	}
	if err != nil {
		return 0, false, err
	}
	groups, err := user.ParseGroupFilter(bytes.NewReader(raw), func(g user.Group) bool {
		return g.Name == name
	})
	if err != nil {
		return 0, false, err
	}
	if len(groups) == 0 {
		return 0, false, nil
	}
	return uint32(groups[0].Gid), true, nil
}

func bkTimestamp(ts int64) *time.Time {
	if ts == -1 {
		return nil
	}
	t := time.Unix(ts/1e9, ts%1e9)
	return &t
}

func fileActionMode(mode int32) os.FileMode {
	fm := layer.UnixModeToFileMode(uint32(mode) & 0o7777)
	fm |= os.FileMode(mode) & (os.ModeSetuid | os.ModeSetgid | os.ModeSticky)
	return fm
}

func (b *buildkitFS) Mkdir(_ context.Context, m, userMnt, groupMnt fileoptypes.Mount, action *pb.FileActionMkDir) error {
	v, done, err := b.openMountView(m, true)
	if err != nil {
		return err
	}
	defer done()
	owner, err := b.resolveChown(action.Owner, userMnt, groupMnt)
	if err != nil {
		return err
	}
	return v.Mkdir(action.Path, fileActionMode(action.Mode), action.MakeParents, owner, bkTimestamp(action.Timestamp))
}

func (b *buildkitFS) Mkfile(_ context.Context, m, userMnt, groupMnt fileoptypes.Mount, action *pb.FileActionMkFile) error {
	v, done, err := b.openMountView(m, true)
	if err != nil {
		return err
	}
	defer done()
	owner, err := b.resolveChown(action.Owner, userMnt, groupMnt)
	if err != nil {
		return err
	}
	return v.Mkfile(action.Path, action.Data, fileActionMode(action.Mode), owner, bkTimestamp(action.Timestamp))
}

func (b *buildkitFS) Symlink(_ context.Context, m, userMnt, groupMnt fileoptypes.Mount, action *pb.FileActionSymlink) error {
	v, done, err := b.openMountView(m, true)
	if err != nil {
		return err
	}
	defer done()
	owner, err := b.resolveChown(action.Owner, userMnt, groupMnt)
	if err != nil {
		return err
	}
	return v.Symlink(action.Oldpath, action.Newpath, owner, bkTimestamp(action.Timestamp))
}

func (b *buildkitFS) Rm(_ context.Context, m fileoptypes.Mount, action *pb.FileActionRm) error {
	v, done, err := b.openMountView(m, true)
	if err != nil {
		return err
	}
	defer done()
	return v.Rm(action.Path, action.AllowNotFound, action.AllowWildcard)
}

func (b *buildkitFS) Copy(ctx context.Context, srcMnt, dstMnt, userMnt, groupMnt fileoptypes.Mount, action *pb.FileActionCopy) error {
	srcView, doneSrc, err := b.openMountView(srcMnt, false)
	if err != nil {
		return err
	}
	defer doneSrc()
	dstView, doneDst, err := b.openMountView(dstMnt, true)
	if err != nil {
		return err
	}
	defer doneDst()
	owner, err := b.resolveChown(action.Owner, userMnt, groupMnt)
	if err != nil {
		return err
	}
	opts := layer.CopyOptions{
		Owner:                            owner,
		ModeStr:                          action.ModeStr,
		Timestamp:                        bkTimestamp(action.Timestamp),
		FollowSymlink:                    action.FollowSymlink,
		DirCopyContents:                  action.DirCopyContents,
		CreateDestPath:                   action.CreateDestPath,
		AllowWildcard:                    action.AllowWildcard,
		AllowEmptyWildcard:               action.AllowEmptyWildcard,
		AlwaysReplaceExistingDestPaths:   action.AlwaysReplaceExistingDestPaths,
		AttemptUnpackDockerCompatibility: action.AttemptUnpackDockerCompatibility,
		IncludePatterns:                  action.IncludePatterns,
		ExcludePatterns:                  action.ExcludePatterns,
	}
	if action.ModeStr == "" && action.Mode >= 0 {
		m := uint16(action.Mode)
		opts.Mode = &m
	}
	return dstView.CopyFrom(ctx, srcView, action.Src, action.Dest, opts)
}

// OpenSnapshotFS implements BuildKit's contenthash.MountOpener so BuildKit's
// radix-tree cache and BoltDB persistence operate over layered decorfs views.
func (b *buildkitFS) OpenSnapshotFS(mounts []mount.Mount) (contenthash.SnapshotFS, error) {
	layers, err := mountLayers(mounts)
	if err != nil {
		return nil, err
	}
	v, err := layer.OpenView(b.host, layers, false, nil)
	if err != nil {
		return nil, err
	}
	return &snapshotView{view: v}, nil
}

type snapshotView struct {
	view *layer.View
}

func (s *snapshotView) Lstat(p string) (os.FileMode, error) {
	return s.view.LstatMode(p)
}

func (s *snapshotView) Readlink(p string) (string, error) {
	return s.view.ReadlinkNoFollow(p)
}

func (s *snapshotView) Walk(p string, fn func(rel string, mode os.FileMode, linkname string) error) error {
	return s.view.WalkTree(p, fn)
}

func (s *snapshotView) Stat(p string) (*fstypes.Stat, error) {
	info, err := s.view.StatNoFollow(p)
	if err != nil {
		return nil, err
	}
	st := entryToFSStat(info, path.Clean("/"+p))
	if info.IsSymlink() {
		st.Mode |= 0o777
	}
	if !info.IsDir() {
		ft := uint32(info.Stat.Mode) & unix.S_IFMT
		if ft == unix.S_IFBLK || ft == unix.S_IFCHR {
			st.Devmajor = int64(info.Stat.Rdev_major)
			st.Devminor = int64(info.Stat.Rdev_minor)
		}
	}
	return st, nil
}

func (s *snapshotView) Open(p string) (io.ReadCloser, error) {
	return s.view.OpenNoFollow(p)
}

func (s *snapshotView) Close() error {
	s.view.Close()
	return nil
}

// ReadFile implements cacheutil.MountReader.
func (b *buildkitFS) ReadFile(_ context.Context, mounts []mount.Mount, req cacheutil.ReadRequest, maxSize int) ([]byte, error) {
	v, err := b.openRawView(mounts)
	if err != nil {
		return nil, &os.PathError{Op: "open", Path: req.Filename, Err: err}
	}
	defer v.Close()
	f, err := v.OpenFile(req.Filename)
	if err != nil {
		return nil, &os.PathError{Op: "open", Path: req.Filename, Err: err}
	}
	defer func() { _ = f.Close() }()

	var rdr io.Reader
	var rangeLimited bool
	if req.Range != nil {
		if req.Range.Offset < 0 || req.Range.Length < 0 {
			return nil, fmt.Errorf("invalid range for %s", req.Filename)
		}
		length := req.Range.Length
		if length > maxSize+1 {
			length = maxSize + 1
			rangeLimited = true
		}
		rdr = io.NewSectionReader(f, int64(req.Range.Offset), int64(length))
	} else {
		rdr = io.LimitReader(f, int64(maxSize)+1)
	}
	dt, err := io.ReadAll(rdr)
	if err != nil {
		return nil, err
	}
	if (req.Range == nil || rangeLimited) && len(dt) > maxSize {
		return nil, fmt.Errorf("%s exceeds maximum allowed size of %d bytes", req.Filename, maxSize)
	}
	return dt, nil
}

// ReadDir implements cacheutil.MountReader.
func (b *buildkitFS) ReadDir(_ context.Context, mounts []mount.Mount, req cacheutil.ReadDirRequest) ([]*fstypes.Stat, error) {
	v, err := b.openRawView(mounts)
	if err != nil {
		return nil, &os.PathError{Op: "readdir", Path: req.Path, Err: err}
	}
	defer v.Close()
	entries, err := v.ReadDirEntries(req.Path)
	if err != nil {
		return nil, err
	}
	var matcher *patternmatcher.PatternMatcher
	if req.IncludePattern != "" {
		matcher, err = patternmatcher.New([]string{req.IncludePattern})
		if err != nil {
			return nil, err
		}
	}
	out := make([]*fstypes.Stat, 0, len(entries))
	for _, e := range entries {
		if matcher != nil {
			if m, err := matcher.MatchesOrParentMatches(e.Name); err != nil || !m {
				continue
			}
		}
		out = append(out, entryToFSStat(e, e.Name))
	}
	return out, nil
}

// StatFile implements cacheutil.MountReader.
func (b *buildkitFS) StatFile(_ context.Context, mounts []mount.Mount, p string) (*fstypes.Stat, error) {
	v, err := b.openRawView(mounts)
	if err != nil {
		return nil, &os.PathError{Op: "stat", Path: p, Err: err}
	}
	defer v.Close()
	info, err := v.StatRaw(p, false)
	if err != nil {
		return nil, &os.PathError{Op: "stat", Path: p, Err: err}
	}
	return entryToFSStat(info, strings.TrimPrefix(path.Clean("/"+p), "/")), nil
}

// OpenFS implements cacheutil.MountReader so BuildKit's local/tar exporters,
// gateway context readers, and attestation readers walk multi-layer overlay
// mounts directly through layer.View + decorfs without host mount(2).
func (b *buildkitFS) OpenFS(mounts []mount.Mount, source string) (fsutil.FS, func() error, error) {
	v, err := b.openRawView(mounts)
	if err != nil {
		return nil, nil, err
	}
	root := path.Clean("/" + filepath.ToSlash(source))
	info, err := v.StatRaw(root, true)
	if err != nil {
		v.Close()
		return nil, nil, &os.PathError{Op: "stat", Path: source, Err: err}
	}
	if !info.IsDir() {
		v.Close()
		return nil, nil, &os.PathError{Op: "stat", Path: source, Err: unix.ENOTDIR}
	}
	var closeOnce sync.Once
	release := func() error {
		closeOnce.Do(v.Close)
		return nil
	}
	return &viewFS{view: v, baseRoot: info.Path}, release, nil
}

type viewFS struct {
	view     *layer.View
	baseRoot string
}

type hardlinkKey struct {
	dev uint64
	ino uint64
}

func relFromBase(baseRoot, entryPath string) string {
	if entryPath == baseRoot {
		return "."
	}
	if baseRoot == "/" {
		return strings.TrimPrefix(entryPath, "/")
	}
	return strings.TrimPrefix(entryPath, baseRoot+"/")
}

func (f *viewFS) Walk(ctx context.Context, target string, fn gofs.WalkDirFunc) error {
	cleanTarget := strings.TrimPrefix(path.Clean("/"+filepath.ToSlash(target)), "/")
	startPath := path.Join(f.baseRoot, cleanTarget)
	seenFiles := make(map[hardlinkKey]string)

	return f.view.WalkEntries(startPath, func(info *layer.EntryInfo) error {
		if err := ctx.Err(); err != nil {
			return err
		}
		rel := relFromBase(f.baseRoot, info.Path)
		if rel == "." {
			return nil
		}
		st := entryToFSStat(info, rel)
		// Clear the socket bit since archive/tar.FileInfoHeader does not handle it
		// (matching fsutil.mkstat).
		st.Mode &^= uint32(os.ModeSocket)
		if info.IsDir() {
			st.Size = 0
		} else {
			ft := uint32(info.Stat.Mode) & unix.S_IFMT
			if ft == unix.S_IFBLK || ft == unix.S_IFCHR {
				st.Devmajor = int64(info.Stat.Rdev_major)
				st.Devminor = int64(info.Stat.Rdev_minor)
			}
			if !info.IsSymlink() && info.Stat.Nlink > 1 {
				key := hardlinkKey{
					dev: unix.Mkdev(info.Stat.Dev_major, info.Stat.Dev_minor),
					ino: info.Stat.Ino,
				}
				if first, ok := seenFiles[key]; ok {
					st.Linkname = first
					st.Size = 0
				} else {
					seenFiles[key] = rel
				}
			}
		}
		return fn(rel, &fsutil.DirEntryInfo{Stat: st}, nil)
	})
}

func (f *viewFS) Open(p string) (io.ReadCloser, error) {
	cleanRel := path.Clean("/" + filepath.ToSlash(p))
	full := path.Join(f.baseRoot, cleanRel)
	return f.view.OpenNoFollow(full)
}

func entryToFSStat(e *layer.EntryInfo, statPath string) *fstypes.Stat {
	mode := uint32(layer.UnixModeToFileMode(uint32(e.Stat.Mode)))
	return &fstypes.Stat{
		Path:     statPath,
		Mode:     mode,
		Uid:      e.Stat.Uid,
		Gid:      e.Stat.Gid,
		Size:     int64(e.Stat.Size),
		ModTime:  time.Unix(e.Stat.Mtime.Sec, int64(e.Stat.Mtime.Nsec)).UnixNano(),
		Linkname: e.Linkname,
		Xattrs:   e.Xattrs,
	}
}
