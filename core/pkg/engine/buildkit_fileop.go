package engine

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"slices"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/engine/internal/layer"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/fsimpl/decorfs"
	"github.com/containerd/containerd/v2/core/mount"
	cerrdefs "github.com/containerd/errdefs"
	"github.com/moby/buildkit/cache"
	"github.com/moby/buildkit/cache/contenthash"
	cacheutil "github.com/moby/buildkit/cache/util"
	"github.com/moby/buildkit/session"
	bkfile "github.com/moby/buildkit/solver/llbsolver/file"
	"github.com/moby/buildkit/solver/llbsolver/ops/fileoptypes"
	"github.com/moby/buildkit/solver/pb"
	"github.com/moby/patternmatcher"
	"github.com/moby/sys/user"
	digest "github.com/opencontainers/go-digest"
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
	if len(mounts) == 0 {
		return nil, os.ErrNotExist
	}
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
	return v.Mkdir(action.Path, os.FileMode(action.Mode)&0o777, action.MakeParents, owner, bkTimestamp(action.Timestamp))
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
	return v.Mkfile(action.Path, action.Data, os.FileMode(action.Mode)&0o777, owner, bkTimestamp(action.Timestamp))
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

// Checksum implements BuildKit's contenthash.ChecksumFunc over layered views.
func (b *buildkitFS) Checksum(ctx context.Context, ref cache.ImmutableRef, p string, opts contenthash.ChecksumOpts, s session.Group) (digest.Digest, error) {
	mountable, err := ref.Mount(ctx, true, s)
	if err != nil {
		return "", err
	}
	mounts, release, err := mountable.Mount()
	if err != nil {
		return "", err
	}
	defer func() { _ = release() }()

	v, err := b.openRawView(mounts)
	if err != nil {
		return "", err
	}
	defer v.Close()
	return checksumView(ctx, v, p, opts)
}

func checksumView(ctx context.Context, v *layer.View, p string, opts contenthash.ChecksumOpts) (digest.Digest, error) {
	var incMatcher, excMatcher *patternmatcher.PatternMatcher
	if len(opts.IncludePatterns) > 0 {
		var err error
		incMatcher, err = patternmatcher.New(opts.IncludePatterns)
		if err != nil {
			return "", fmt.Errorf("invalid include patterns: %w", err)
		}
	}
	if len(opts.ExcludePatterns) > 0 {
		var err error
		excMatcher, err = patternmatcher.New(opts.ExcludePatterns)
		if err != nil {
			return "", fmt.Errorf("invalid exclude patterns: %w", err)
		}
	}

	var roots []string
	if opts.Wildcard {
		var err error
		roots, err = v.ResolveWildcards(p, opts.FollowLinks)
		if err != nil {
			return "", err
		}
		if len(roots) == 0 {
			if len(opts.RequiredPaths) > 0 {
				return "", fmt.Errorf("%q: %w", opts.RequiredPaths[0], cerrdefs.ErrNotFound)
			}
			return digest.FromBytes(nil), nil
		}
	} else {
		roots = []string{path.Clean("/" + p)}
	}

	h := sha256.New()
	var matchedPaths []string
	followRoot := opts.FollowLinks || strings.HasSuffix(p, "/")
	for _, root := range roots {
		info, err := v.StatRaw(root, followRoot)
		if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOTDIR) {
			if opts.Wildcard {
				continue
			}
			return "", fmt.Errorf("%q: %w", p, cerrdefs.ErrNotFound)
		}
		if err != nil {
			return "", err
		}
		if _, err := hashEntryRecursive(ctx, v, info, "", incMatcher, excMatcher, opts.IncludePatterns, &matchedPaths, h); err != nil {
			return "", err
		}
	}
	for _, req := range opts.RequiredPaths {
		cleanReq := path.Clean("/" + req)
		found := slices.ContainsFunc(matchedPaths, func(mp string) bool {
			return mp == cleanReq || strings.HasPrefix(mp, cleanReq+"/")
		})
		if !found {
			return "", fmt.Errorf("%q: %w", req, cerrdefs.ErrNotFound)
		}
	}
	return digest.NewDigest(digest.SHA256, h), nil
}

func hashEntryRecursive(
	ctx context.Context,
	v *layer.View,
	info *layer.EntryInfo,
	rel string,
	incMatcher, excMatcher *patternmatcher.PatternMatcher,
	incPatterns []string,
	matchedPaths *[]string,
	h io.Writer,
) (bool, error) {
	if err := ctx.Err(); err != nil {
		return false, err
	}
	directMatch := true
	if rel != "" {
		if excMatcher != nil {
			if m, err := excMatcher.MatchesOrParentMatches(rel); err == nil && m {
				return false, nil
			}
		}
		if incMatcher != nil {
			m, err := incMatcher.MatchesOrParentMatches(rel)
			if err != nil || !m {
				directMatch = false
				if !info.IsDir() || !dirCouldMatchInclude(rel, incPatterns) {
					return false, nil
				}
			}
		}
	} else if info.IsDir() && incMatcher != nil {
		directMatch = false
	}

	if !info.IsDir() {
		*matchedPaths = append(*matchedPaths, info.Path)
		return true, hashOneEntry(v, info, h)
	}
	if directMatch {
		*matchedPaths = append(*matchedPaths, info.Path)
		if err := hashOneEntry(v, info, h); err != nil {
			return false, err
		}
	}
	children, err := v.ReadDirEntries(info.Path)
	if err != nil {
		return false, err
	}
	childMatched := false
	for _, child := range children {
		childRel := child.Name
		if rel != "" {
			childRel = rel + "/" + child.Name
		}
		m, err := hashEntryRecursive(ctx, v, child, childRel, incMatcher, excMatcher, incPatterns, matchedPaths, h)
		if err != nil {
			return false, err
		}
		if m {
			childMatched = true
		}
	}
	if !directMatch && childMatched {
		*matchedPaths = append(*matchedPaths, info.Path)
		if err := hashOneEntry(v, info, h); err != nil {
			return false, err
		}
	}
	return directMatch || childMatched, nil
}

func hashOneEntry(v *layer.View, info *layer.EntryInfo, h io.Writer) error {
	var hdr [24]byte
	binary.LittleEndian.PutUint32(hdr[0:4], uint32(info.Stat.Mode))
	binary.LittleEndian.PutUint32(hdr[4:8], info.Stat.Uid)
	binary.LittleEndian.PutUint32(hdr[8:12], info.Stat.Gid)
	binary.LittleEndian.PutUint64(hdr[12:20], info.Stat.Size)
	binary.LittleEndian.PutUint32(hdr[20:24], uint32(len(info.Path)))
	_, _ = h.Write(hdr[:])
	_, _ = io.WriteString(h, info.Path)
	if info.IsSymlink() {
		_, _ = io.WriteString(h, "\x00L"+info.Linkname)
	}
	if len(info.Xattrs) > 0 {
		keys := make([]string, 0, len(info.Xattrs))
		for k := range info.Xattrs {
			keys = append(keys, k)
		}
		slices.Sort(keys)
		for _, k := range keys {
			_, _ = io.WriteString(h, "\x00X"+k+"\x00")
			_, _ = h.Write(info.Xattrs[k])
		}
	}
	if info.IsRegular() {
		f, err := v.OpenFile(info.Path)
		if err != nil {
			return err
		}
		_, copyErr := io.Copy(h, f)
		closeErr := f.Close()
		if err := errors.Join(copyErr, closeErr); err != nil {
			return err
		}
	}
	return nil
}

func dirCouldMatchInclude(rel string, patterns []string) bool {
	prefix := rel + "/"
	for _, pat := range patterns {
		cleanPat := strings.TrimPrefix(path.Clean("/"+pat), "/")
		if strings.HasPrefix(cleanPat, prefix) || strings.ContainsAny(cleanPat, "*?[") {
			return true
		}
	}
	return false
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

func entryToFSStat(e *layer.EntryInfo, statPath string) *fstypes.Stat {
	mode := uint32(unixModeToFileMode(uint32(e.Stat.Mode)))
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
