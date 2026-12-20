package layer

import (
	"archive/tar"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"slices"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/fsimpl/decorfs"
	"github.com/moby/go-archive/compression"
	"github.com/moby/patternmatcher"
	modeparse "github.com/tonistiigi/dchapes-mode"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
)

// CopyOptions controls a BuildKit-style FileActionCopy between two merged Views.
type CopyOptions struct {
	Owner                            *Owner
	Mode                             *uint16 // Unix permission and special bits (0o7777).
	ModeStr                          string
	Timestamp                        *time.Time
	FollowSymlink                    bool
	DirCopyContents                  bool
	CreateDestPath                   bool
	AllowWildcard                    bool
	AllowEmptyWildcard               bool
	AlwaysReplaceExistingDestPaths   bool
	AttemptUnpackDockerCompatibility bool
	IncludePatterns                  []string
	ExcludePatterns                  []string
}

// CopyFrom copies srcPath (or its wildcard matches) from src into destPath in v,
// reading and writing all entries and virtual metadata through decorfs.
func (v *View) CopyFrom(ctx context.Context, src *View, srcPath, destPath string, opts CopyOptions) error {
	cleanSrc := preserveTrailingSep(srcPath)
	cleanDest := preserveTrailingSep(destPath)
	if err := v.checkCopyDestParent(cleanDest, destPath, opts.CreateDestPath); err != nil {
		return err
	}
	matches, err := resolveCopySources(src, cleanSrc, opts)
	if err != nil || len(matches) == 0 {
		return err
	}
	cp, err := newViewCopier(ctx, src, v, opts)
	if err != nil {
		return err
	}

	destTrailingDir := cleanDest == "/" || strings.HasSuffix(cleanDest, "/") || strings.HasSuffix(cleanDest, "/.")
	multiple := len(matches) > 1
	for _, m := range matches {
		if err := ctx.Err(); err != nil {
			return err
		}
		if opts.AttemptUnpackDockerCompatibility {
			unpacked, err := cp.tryUnpack(m, cleanDest)
			if err != nil {
				return err
			}
			if unpacked {
				continue
			}
		}
		if err := cp.copyOne(m, cleanDest, destTrailingDir || multiple); err != nil {
			return err
		}
	}
	return cp.finishDirs()
}

func (v *View) checkCopyDestParent(cleanDest, rawDest string, createDestPath bool) error {
	if createDestPath {
		return nil
	}
	parent := path.Dir(strings.TrimSuffix(cleanDest, "/"))
	if parent == "" || parent == "." {
		parent = "/"
	}
	node, err := v.resolve(parent, true)
	if err != nil {
		return fmt.Errorf("failed to stat %s: %w", rawDest, err)
	}
	node.close()
	return nil
}

func resolveCopySources(src *View, cleanSrc string, opts CopyOptions) ([]string, error) {
	if !opts.AllowWildcard {
		return []string{cleanSrc}, nil
	}
	matches, err := src.ResolveWildcards(cleanSrc, opts.FollowSymlink)
	if err != nil {
		return nil, err
	}
	if len(matches) == 0 && !opts.AllowEmptyWildcard {
		return nil, fmt.Errorf("%s: not found", cleanSrc)
	}
	return matches, nil
}

// PathFilter evaluates BuildKit include/exclude glob patterns against paths
// relative to a copy or checksum root.
type PathFilter struct {
	includePatterns []string
	incMatcher      *patternmatcher.PatternMatcher
	excMatcher      *patternmatcher.PatternMatcher
}

// NewPathFilter compiles optional include and exclude pattern lists.
func NewPathFilter(includes, excludes []string) (*PathFilter, error) {
	f := &PathFilter{includePatterns: includes}
	if len(includes) > 0 {
		m, err := patternmatcher.New(includes)
		if err != nil {
			return nil, fmt.Errorf("invalid include patterns: %w", err)
		}
		f.incMatcher = m
	}
	if len(excludes) > 0 {
		m, err := patternmatcher.New(excludes)
		if err != nil {
			return nil, fmt.Errorf("invalid exclude patterns: %w", err)
		}
		f.excMatcher = m
	}
	return f, nil
}

// HasInclude reports whether any include patterns are configured.
func (f *PathFilter) HasInclude() bool {
	return f != nil && f.incMatcher != nil
}

// MatchesDirect reports whether rel directly matches the filter as a non-dir entry.
func (f *PathFilter) MatchesDirect(rel string) bool {
	direct, _ := f.Classify(rel, false)
	return direct
}

// Classify reports whether rel directly matches and whether traversal should
// recurse into rel when isDir is true.
func (f *PathFilter) Classify(rel string, isDir bool) (direct, recurse bool) {
	if f == nil {
		return true, isDir
	}
	if f.excMatcher != nil {
		if matched, err := f.excMatcher.MatchesOrParentMatches(rel); err == nil && matched {
			return false, false
		}
	}
	if f.incMatcher == nil {
		return true, isDir
	}
	if matched, err := f.incMatcher.MatchesOrParentMatches(rel); err == nil && matched {
		return true, isDir
	}
	if isDir && dirCouldMatchInclude(rel, f.includePatterns) {
		return false, true
	}
	return false, false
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

func newViewCopier(ctx context.Context, src, dst *View, opts CopyOptions) (*viewCopier, error) {
	filter, err := NewPathFilter(opts.IncludePatterns, opts.ExcludePatterns)
	if err != nil {
		return nil, err
	}
	return &viewCopier{
		ctx:    ctx,
		src:    src,
		dst:    dst,
		opts:   opts,
		filter: filter,
		links:  make(map[inodeID]string),
	}, nil
}

type deferredCopyDir struct {
	targetPath string
	perm       uint16
	mtime      time.Time
}

type viewCopier struct {
	ctx    context.Context
	src    *View
	dst    *View
	opts   CopyOptions
	filter *PathFilter
	links  map[inodeID]string
	dirs   []deferredCopyDir
}

func (c *viewCopier) tryUnpack(srcPath, destPath string) (bool, error) {
	node, err := c.src.resolve(srcPath, c.opts.FollowSymlink)
	if err != nil {
		return false, nil
	}
	if uint32(node.stat.Mode)&unix.S_IFMT != unix.S_IFREG {
		node.close()
		return false, nil
	}
	fd, err := node.file.Open(unix.O_RDONLY)
	node.close()
	if err != nil {
		return false, nil
	}
	f := os.NewFile(uintptr(fd), srcPath)
	defer func() { _ = f.Close() }()

	probe, err := compression.DecompressStream(f)
	if err != nil {
		return false, nil
	}
	_, tarErr := tar.NewReader(probe).Next()
	_ = probe.Close()
	if tarErr != nil {
		return false, nil
	}

	if _, err := f.Seek(0, io.SeekStart); err != nil {
		return false, err
	}
	cleanDest := path.Clean("/" + destPath)
	if err := c.dst.Mkdir(cleanDest, 0o755, true, c.opts.Owner, c.opts.Timestamp); err != nil {
		return false, err
	}
	decompressed, err := compression.DecompressStream(f)
	if err != nil {
		return false, err
	}
	defer func() { _ = decompressed.Close() }()

	exOpts := ExtractOptions{AllowOverwriteDirWithFile: true}
	if c.opts.Owner != nil {
		uid, gid := int(c.opts.Owner.UID), int(c.opts.Owner.GID)
		exOpts.ChownUID = &uid
		exOpts.ChownGID = &gid
	}
	return true, c.dst.ExtractToDir(cleanDest, false, exOpts, decompressed)
}

func (c *viewCopier) copyOne(srcPath, destPath string, destHintDir bool) error {
	srcTrailingDot := strings.HasSuffix(srcPath, "/.") || srcPath == "." || srcPath == "/"
	srcNode, err := c.src.resolve(srcPath, c.opts.FollowSymlink || srcTrailingDot)
	if err != nil {
		return err
	}
	defer srcNode.close()

	destClean := path.Clean("/" + destPath)
	destIsDir := destHintDir
	if !destIsDir && !c.opts.AlwaysReplaceExistingDestPaths {
		if existing, err := c.dst.resolve(destClean, true); err == nil {
			destIsDir = existing.isDir()
			existing.close()
		}
	}

	srcBase := path.Base(path.Clean("/" + srcPath))
	if srcNode.isDir() {
		targetDir := destClean
		if !c.opts.DirCopyContents && !srcTrailingDot && destIsDir {
			targetDir = path.Join(destClean, srcBase)
		}
		if err := c.ensureTargetDir(srcNode, targetDir); err != nil {
			return err
		}
		return c.copyDirChildren(srcNode, targetDir, "")
	}

	targetPath := destClean
	if destIsDir {
		targetPath = path.Join(destClean, srcBase)
	}
	if !c.filter.MatchesDirect(srcBase) {
		return nil
	}
	return c.copyNode(srcNode, targetPath)
}

func (c *viewCopier) copyDirChildren(dirNode *resolvedNode, dstDirPath, relPrefix string) error {
	names, err := c.src.mergedDirNames(dirNode)
	if err != nil {
		return err
	}
	for _, name := range names {
		if err := c.ctx.Err(); err != nil {
			return err
		}
		childRel := name
		if relPrefix != "" {
			childRel = relPrefix + "/" + name
		}
		childSrcPath := path.Join(dirNode.path, name)
		childNode, err := c.src.lookupNoFollow(childSrcPath)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return err
		}
		isDir := childNode.isDir()
		direct, recurse := c.filter.Classify(childRel, isDir)
		if !direct && !recurse {
			childNode.close()
			continue
		}
		dstChildPath := path.Join(dstDirPath, name)
		if isDir {
			if direct {
				if err := c.ensureTargetDir(childNode, dstChildPath); err != nil {
					childNode.close()
					return err
				}
			}
			err = c.copyDirChildren(childNode, dstChildPath, childRel)
			childNode.close()
			if err != nil {
				return err
			}
			continue
		}
		err = c.copyNode(childNode, dstChildPath)
		childNode.close()
		if err != nil {
			return err
		}
	}
	return nil
}

func (c *viewCopier) ensureTargetDir(srcNode *resolvedNode, dstDirPath string) error {
	dstDirPath = path.Clean("/" + dstDirPath)
	if dstDirPath == "/" {
		return nil
	}
	parentDir, parentMount, resolvedParent, err := c.dst.ensureWritableDir(path.Dir(dstDirPath), false, c.opts.Owner, c.opts.Timestamp)
	if err != nil {
		return err
	}
	defer parentDir.Close()

	base := path.Base(dstDirPath)
	fullPath := path.Join(resolvedParent, base)

	uid, gid := c.entryOwner(srcNode)
	perm, err := c.entryPerm(srcNode)
	if err != nil {
		return err
	}
	mtime := c.entryMtime(srcNode)

	existed, existingIsDir := false, false
	if ex, err := c.dst.lookupNoFollow(fullPath); err == nil {
		existed = true
		existingIsDir = ex.isDir()
		ex.close()
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}

	if existed && existingIsDir {
		dir, err := parentDir.Lookup(base)
		if errors.Is(err, unix.ENOENT) && parentMount == nil {
			dir, err = parentDir.Mkdir(base, 0o700, uid, gid)
		}
		if err != nil {
			return mapHostErr(err)
		}
		defer dir.Close()
		if _, err := dir.SetStat(&linux.Statx{Mask: linux.STATX_UID | linux.STATX_GID, UID: uint32(uid), GID: uint32(gid)}, false); err != nil {
			return err
		}
		if err := copyXattrs(srcNode.file, dir); err != nil {
			return err
		}
		c.dirs = append(c.dirs, deferredCopyDir{targetPath: fullPath, perm: perm, mtime: mtime})
		return nil
	}

	if existed {
		if err := parentDir.RemoveAll(base); err != nil {
			return mapHostErr(err)
		}
	}
	needOpaque := existed && !existingIsDir
	if parentMount == nil {
		if err := parentDir.Unlink(whiteoutPrefix+base, 0); err == nil {
			needOpaque = true
		} else if !errors.Is(err, unix.ENOENT) {
			return mapHostErr(err)
		}
	}
	dir, err := parentDir.Mkdir(base, 0o700, uid, gid)
	if err != nil {
		return mapHostErr(err)
	}
	defer dir.Close()
	if needOpaque {
		if err := dir.SetXattr(OpaqueXattr, "y", 0); err != nil {
			return err
		}
	}
	if err := copyXattrs(srcNode.file, dir); err != nil {
		return err
	}
	c.dirs = append(c.dirs, deferredCopyDir{targetPath: fullPath, perm: perm, mtime: mtime})
	return nil
}

func (c *viewCopier) copyNode(srcNode *resolvedNode, dstPath string) error {
	dstPath = path.Clean("/" + dstPath)
	parentDir, parentMount, resolvedParent, err := c.dst.ensureWritableDir(path.Dir(dstPath), false, c.opts.Owner, c.opts.Timestamp)
	if err != nil {
		return err
	}
	defer parentDir.Close()

	base := path.Base(dstPath)
	fullPath := path.Join(resolvedParent, base)
	if err := parentDir.RemoveAll(base); err != nil {
		return mapHostErr(err)
	}
	if parentMount == nil {
		if err := parentDir.Unlink(whiteoutPrefix+base, 0); err != nil && !errors.Is(err, unix.ENOENT) {
			return mapHostErr(err)
		}
	}

	fileType := uint32(srcNode.stat.Mode) & unix.S_IFMT
	if c.tryHardlink(srcNode, fileType, parentDir, base, fullPath) {
		return nil
	}

	uid, gid := c.entryOwner(srcNode)
	perm, err := c.entryPerm(srcNode)
	if err != nil {
		return err
	}
	mtime := c.entryMtime(srcNode)

	dstFile, err := createCopiedNode(srcNode, fileType, parentDir, base, fullPath, perm, uid, gid)
	if dstFile != nil {
		defer dstFile.Close()
	}
	if err != nil {
		return mapHostErr(err)
	}
	if dstFile == nil {
		return nil
	}
	if err := copyXattrs(srcNode.file, dstFile); err != nil {
		return err
	}
	return applyModeAndMtime(dstFile, perm, fileType == unix.S_IFLNK, &mtime)
}

func (c *viewCopier) tryHardlink(srcNode *resolvedNode, fileType uint32, parentDir *decorfs.HostFile, base, fullPath string) bool {
	if (fileType != unix.S_IFREG && fileType != unix.S_IFIFO) || srcNode.stat.Nlink <= 1 {
		return false
	}
	id := inodeID{dev: unix.Mkdev(srcNode.stat.Dev_major, srcNode.stat.Dev_minor), ino: srcNode.stat.Ino}
	first, seen := c.links[id]
	if !seen {
		c.links[id] = fullPath
		return false
	}
	targetNode, err := c.dst.resolve(first, false)
	if err != nil {
		return false
	}
	linked, lerr := parentDir.Link(targetNode.file, base)
	targetNode.close()
	if lerr != nil {
		return false
	}
	linked.Close()
	return true
}

func createCopiedNode(
	srcNode *resolvedNode,
	fileType uint32,
	parentDir *decorfs.HostFile,
	base, fullPath string,
	perm uint16,
	uid auth.KUID,
	gid auth.KGID,
) (*decorfs.HostFile, error) {
	switch fileType {
	case unix.S_IFREG:
		dstFile, dstFD, err := parentDir.Create(base, unix.O_WRONLY, 0o600, uid, gid)
		if err != nil {
			return nil, err
		}
		srcFD, serr := srcNode.file.Open(unix.O_RDONLY)
		if serr != nil {
			_ = unix.Close(dstFD)
			dstFile.Close()
			return nil, serr
		}
		in := os.NewFile(uintptr(srcFD), srcNode.path)
		out := os.NewFile(uintptr(dstFD), fullPath)
		_, copyErr := io.Copy(out, in)
		return dstFile, errors.Join(copyErr, in.Close(), out.Close())
	case unix.S_IFLNK:
		target, err := srcNode.file.Readlink()
		if err != nil {
			return nil, err
		}
		return parentDir.Symlink(base, target, uid, gid)
	case unix.S_IFIFO:
		return parentDir.Mknod(base, linux.ModeNamedPipe|linux.FileMode(perm&0o7777), uid, gid, 0, 0)
	case unix.S_IFCHR, unix.S_IFBLK, unix.S_IFSOCK:
		return nil, nil
	default:
		return nil, fmt.Errorf("copying unsupported file mode %#o at %s", srcNode.stat.Mode, srcNode.path)
	}
}

func (c *viewCopier) finishDirs() error {
	for _, d := range slices.Backward(c.dirs) {
		dir, _, err := c.dst.openOrCopyUpDir(d.targetPath, false)
		if err != nil {
			return fmt.Errorf("finalizing directory %s: %w", d.targetPath, err)
		}
		err = applyModeAndMtime(dir, d.perm, false, &d.mtime)
		dir.Close()
		if err != nil {
			return fmt.Errorf("finalizing directory %s: %w", d.targetPath, err)
		}
	}
	return nil
}

func (c *viewCopier) entryOwner(srcNode *resolvedNode) (auth.KUID, auth.KGID) {
	if c.opts.Owner != nil {
		return auth.KUID(c.opts.Owner.UID), auth.KGID(c.opts.Owner.GID)
	}
	return auth.KUID(srcNode.stat.Uid), auth.KGID(srcNode.stat.Gid)
}

func (c *viewCopier) entryPerm(srcNode *resolvedNode) (uint16, error) {
	if c.opts.ModeStr != "" {
		parsed, err := modeparse.Parse(c.opts.ModeStr)
		if err != nil {
			return 0, fmt.Errorf("invalid mode %q: %w", c.opts.ModeStr, err)
		}
		return fileModeToUnixPerm(parsed.Apply(UnixModeToFileMode(uint32(srcNode.stat.Mode)))), nil
	}
	if c.opts.Mode != nil {
		return *c.opts.Mode & 0o7777, nil
	}
	return srcNode.stat.Mode & 0o7777, nil
}

func (c *viewCopier) entryMtime(srcNode *resolvedNode) time.Time {
	if c.opts.Timestamp != nil {
		return *c.opts.Timestamp
	}
	return statTime(srcNode.stat.Mtime)
}

func copyXattrs(src, dst *decorfs.HostFile) error {
	_, pax, err := readXattrs(src)
	if err != nil {
		return err
	}
	for k, val := range pax {
		name, ok := strings.CutPrefix(k, xattrRecord)
		if !ok {
			continue
		}
		if err := dst.SetXattr(name, val, 0); err != nil && !errors.Is(err, unix.EOPNOTSUPP) {
			return err
		}
	}
	return nil
}

func preserveTrailingSep(p string) string {
	cleanPath := path.Clean("/" + p)
	if strings.HasSuffix(p, "/.") || p == "." {
		if cleanPath == "/" {
			return "/."
		}
		return cleanPath + "/."
	}
	if strings.HasSuffix(p, "/") && cleanPath != "/" {
		return cleanPath + "/"
	}
	return cleanPath
}
