package layer

import (
	"archive/tar"
	"errors"
	"fmt"
	"io"
	"os"
	"path"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/fsimpl/decorfs"
	"golang.org/x/sys/unix"
)

type inodeID struct {
	dev uint64
	ino uint64
}

// Export writes dir as an uncompressed OCI layer tar to w. Whiteout files
// (.wh.<name>) are kept as-is, directories with OpaqueXattr emit .wh..wh..opq,
// and virtual owners, xattrs and hardlinks are read through decorfs.
// If sourceDateEpoch is non-nil, timestamps newer than it are clamped.
func Export(host *decorfs.Host, dir string, w io.Writer, sourceDateEpoch *time.Time) (retErr error) {
	root, err := host.Resolve(dir, false)
	if err != nil {
		return err
	}
	defer root.Close()

	tw := tar.NewWriter(w)
	defer func() {
		if closeErr := tw.Close(); closeErr != nil && retErr == nil {
			retErr = closeErr
		}
	}()

	e := &exporter{tarPacker: newTarPacker(tw, sourceDateEpoch, nil)}
	opaque, _, err := readXattrs(root)
	if err != nil {
		return fmt.Errorf("layer root %s: %w", dir, err)
	}
	if opaque {
		var stat unix.Statx_t
		if err := root.Stat(root.FD(), &stat); err != nil {
			return fmt.Errorf("layer root %s: %w", dir, err)
		}
		if err := e.writeOpaque("", statTime(stat.Mtime)); err != nil {
			return err
		}
	}
	return e.walkDir(root, "")
}

type exporter struct {
	tarPacker
}

func (e *exporter) walkDir(dir *decorfs.HostFile, prefix string) error {
	entries, err := readDirSortedRaw(dir)
	if err != nil {
		return err
	}
	for _, entry := range entries {
		child, err := dir.Lookup(entry.Name)
		if errors.Is(err, unix.ENOENT) {
			continue
		}
		if err != nil {
			return fmt.Errorf("layer entry %q: %w", path.Join(prefix, entry.Name), err)
		}
		rel := entry.Name
		if prefix != "" {
			rel = prefix + "/" + entry.Name
		}
		err = e.exportEntry(child, rel)
		child.Close()
		if err != nil {
			return fmt.Errorf("layer entry %q: %w", rel, err)
		}
	}
	return nil
}

func (e *exporter) exportEntry(file *decorfs.HostFile, rel string) error {
	var stat unix.Statx_t
	if err := file.Stat(file.FD(), &stat); err != nil {
		return err
	}
	return e.writeEntry(file, &stat, rel, func(opaque bool) error {
		if opaque {
			if err := e.writeOpaque(rel, statTime(stat.Mtime)); err != nil {
				return err
			}
		}
		return e.walkDir(file, rel)
	})
}

func (e *exporter) writeOpaque(dir string, mtime time.Time) error {
	name := opaqueMarker
	if dir != "" {
		name = dir + "/" + opaqueMarker
	}
	return e.tw.WriteHeader(&tar.Header{
		Name:     name,
		Typeflag: tar.TypeReg,
		Mode:     0,
		ModTime:  e.clampTime(mtime),
		Format:   tar.FormatPAX,
	})
}

// tarPacker writes decorfs entries into a tar stream with hardlink
// deduplication, optional timestamp clamping (Export), and optional host error
// mapping (Archive).
type tarPacker struct {
	tw     *tar.Writer
	epoch  *time.Time
	links  map[inodeID]string
	mapErr func(error) error
}

func newTarPacker(tw *tar.Writer, epoch *time.Time, mapErr func(error) error) tarPacker {
	return tarPacker{
		tw:     tw,
		epoch:  epoch,
		links:  make(map[inodeID]string),
		mapErr: mapErr,
	}
}

func (p *tarPacker) wrapErr(err error) error {
	if err != nil && p.mapErr != nil {
		return p.mapErr(err)
	}
	return err
}

func (p *tarPacker) writeDirHeader(file *decorfs.HostFile, stat *unix.Statx_t, name string) (bool, error) {
	opaque, paxRecords, err := readXattrs(file)
	if err != nil {
		return false, err
	}
	hdr := p.baseHeader(stat, name, paxRecords)
	hdr.Typeflag = tar.TypeDir
	return opaque, p.tw.WriteHeader(hdr)
}

func (p *tarPacker) writeEntry(file *decorfs.HostFile, stat *unix.Statx_t, rel string, onDir func(opaque bool) error) error {
	fileType := uint32(stat.Mode) & unix.S_IFMT
	if fileType == unix.S_IFSOCK {
		// Tar archives cannot represent sockets, matching containerd/moby archive.
		return nil
	}
	opaque, paxRecords, err := readXattrs(file)
	if err != nil {
		return err
	}
	hdr := p.baseHeader(stat, rel, paxRecords)
	switch fileType {
	case unix.S_IFDIR:
		hdr.Typeflag = tar.TypeDir
		hdr.Name = rel + "/"
		if err := p.tw.WriteHeader(hdr); err != nil {
			return err
		}
		return onDir(opaque)
	case unix.S_IFLNK:
		target, err := file.Readlink()
		if err != nil {
			return p.wrapErr(err)
		}
		hdr.Typeflag = tar.TypeSymlink
		hdr.Linkname = target
		hdr.Mode = 0o777
		return p.tw.WriteHeader(hdr)
	case unix.S_IFREG:
		if linked, err := p.writeHardlinkIfSeen(stat, hdr, rel); linked || err != nil {
			return err
		}
		return p.writeRegular(file, hdr, int64(stat.Size))
	case unix.S_IFIFO:
		if linked, err := p.writeHardlinkIfSeen(stat, hdr, rel); linked || err != nil {
			return err
		}
		hdr.Typeflag = tar.TypeFifo
		return p.tw.WriteHeader(hdr)
	case unix.S_IFCHR, unix.S_IFBLK:
		if linked, err := p.writeHardlinkIfSeen(stat, hdr, rel); linked || err != nil {
			return err
		}
		if fileType == unix.S_IFCHR {
			hdr.Typeflag = tar.TypeChar
		} else {
			hdr.Typeflag = tar.TypeBlock
		}
		hdr.Devmajor = int64(stat.Rdev_major)
		hdr.Devminor = int64(stat.Rdev_minor)
		return p.tw.WriteHeader(hdr)
	default:
		return fmt.Errorf("unsupported file mode %#o", stat.Mode)
	}
}

func (p *tarPacker) baseHeader(stat *unix.Statx_t, name string, paxRecords map[string]string) *tar.Header {
	return &tar.Header{
		Name:       name,
		Mode:       int64(stat.Mode & 0o7777),
		Uid:        int(stat.Uid),
		Gid:        int(stat.Gid),
		ModTime:    p.clampTime(statTime(stat.Mtime)),
		AccessTime: p.clampTime(statTime(stat.Atime)),
		Format:     tar.FormatPAX,
		PAXRecords: paxRecords,
	}
}

func (p *tarPacker) writeRegular(file *decorfs.HostFile, hdr *tar.Header, size int64) error {
	hdr.Typeflag = tar.TypeReg
	hdr.Size = size
	if size == 0 {
		// Empty files (including 0000-mode .wh.* markers) need no data FD open.
		return p.tw.WriteHeader(hdr)
	}
	fd, err := file.Open(unix.O_RDONLY)
	if err != nil {
		return p.wrapErr(err)
	}
	data := os.NewFile(uintptr(fd), hdr.Name)
	defer func() { _ = data.Close() }()
	if err := p.tw.WriteHeader(hdr); err != nil {
		return err
	}
	_, err = io.CopyN(p.tw, data, size)
	return err
}

func (p *tarPacker) writeHardlinkIfSeen(stat *unix.Statx_t, hdr *tar.Header, rel string) (bool, error) {
	if stat.Nlink <= 1 {
		return false, nil
	}
	id := inodeID{dev: unix.Mkdev(stat.Dev_major, stat.Dev_minor), ino: stat.Ino}
	if first, seen := p.links[id]; seen {
		hdr.Typeflag = tar.TypeLink
		hdr.Linkname = first
		hdr.Size = 0
		hdr.PAXRecords = nil
		return true, p.tw.WriteHeader(hdr)
	}
	p.links[id] = rel
	return false, nil
}

func (p *tarPacker) clampTime(t time.Time) time.Time {
	if p.epoch != nil && t.After(*p.epoch) {
		return *p.epoch
	}
	return t
}

func readXattrs(file *decorfs.HostFile) (bool, map[string]string, error) {
	names, err := file.ListXattr(0)
	if err != nil {
		return false, nil, err
	}
	var opaque bool
	var records map[string]string
	for _, name := range names {
		val, err := file.GetXattr(name, 0)
		if errors.Is(err, unix.ENODATA) {
			continue
		}
		if err != nil {
			return false, nil, fmt.Errorf("reading xattr %q: %w", name, err)
		}
		if name == OpaqueXattr && val == "y" {
			opaque = true
			continue
		}
		if strings.HasPrefix(name, "trusted.overlay.") || strings.HasPrefix(name, "user.overlay.") {
			continue
		}
		if records == nil {
			records = make(map[string]string)
		}
		records[xattrRecord+name] = val
	}
	return opaque, records, nil
}

func statTime(ts unix.StatxTimestamp) time.Time {
	return time.Unix(ts.Sec, int64(ts.Nsec)).UTC()
}
