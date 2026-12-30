//go:build linux || android

package decorfs

import (
	"crypto/rand"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"hash/crc32"
	"os"
	"path/filepath"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs/internal/statx"
	"golang.org/x/sys/unix"
)

const (
	l2sIntentMagic      = 0x31494c41 // "ALI1"
	l2sIntentHeaderSize = 52
)

type l2sIntent struct {
	parentID   fileID
	bodyID     fileID
	parentPath string
	oldName    string
	bodyPath   string
}

func (f *HostFile) Link(target *HostFile, name string) (*HostFile, error) {
	source := target
	if source == nil || source.fs != f.fs {
		return nil, unix.EXDEV
	}
	if f.readonly {
		return nil, unix.EROFS
	}
	if source.fileType == unix.S_IFDIR {
		return nil, unix.EPERM
	}
	if !f.validName(name) || f.hidden(name) {
		return nil, unix.EINVAL
	}
	// Fast path: native hardlink without bucket locks when permitted by host.
	nativeErr := f.access(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Linkat(unix.AT_FDCWD, f.fs.procPath(source.FD()), f.FD(), name, unix.AT_SYMLINK_FOLLOW)
	})
	if nativeErr == nil {
		source.BumpAttr()
		return f.Lookup(name)
	}
	if !errors.Is(nativeErr, unix.EPERM) && !errors.Is(nativeErr, unix.EACCES) && !errors.Is(nativeErr, unix.EOPNOTSUPP) {
		return nil, nativeErr
	}
	if source.readonly {
		return nil, nativeErr
	}
	var stat unix.Statx_t
	if statErr := source.rawStat(source.FD(), &stat); statErr != nil {
		return nil, statErr
	}
	if stat.Uid != f.fs.hostUID || stat.Nlink == 0 {
		return nil, nativeErr
	}
	for {
		if err := f.fs.waitL2SConvert(); err != nil {
			return nil, err
		}
		// Common l2s path: source is already backed by a managed object.
		if child, handled, err := f.tryLinkExistingAlias(source, name); handled {
			return child, err
		}
		origin, err := source.sourceName()
		if err != nil {
			return nil, err
		}
		if origin == nil {
			continue // Another process converted source while we looked it up.
		}
		child, retry, err := f.convertAndLink(source, origin, name)
		origin.parent.Close()
		if retry {
			continue
		}
		return child, err
	}
}

func (f *HostFile) tryLinkExistingAlias(source *HostFile, name string) (*HostFile, bool, error) {
	unlock, err := f.fs.lockFiles(true, f, source)
	if err != nil {
		return nil, true, err
	}
	defer unlock()
	row, found, err := f.fs.store.findLink(source.id)
	if err != nil {
		return nil, true, err
	}
	if !found {
		return nil, false, nil
	}
	child, err := f.linkAliasLocked(row, name)
	return child, true, err
}

func (f *HostFile) convertAndLink(source *HostFile, origin *nameRef, name string) (*HostFile, bool, error) {
	releaseConvert, err := f.fs.lockL2SConvert()
	if err != nil {
		return nil, false, err
	}
	defer releaseConvert()

	unlock, err := f.fs.lockFiles(true, f, origin.parent, source)
	if err != nil {
		return nil, false, err
	}
	defer unlock()

	// Re-check whether a concurrent process converted source before we entered.
	if row, found, err := f.fs.store.findLink(source.id); err != nil {
		return nil, false, err
	} else if found {
		child, err := f.linkAliasLocked(row, name)
		return child, false, err
	}
	child, err := f.convertLinkLocked(source, origin, name)
	if errors.Is(err, unix.ESTALE) {
		return nil, true, nil
	}
	return child, false, err
}

func (f *HostFile) sourceName() (*nameRef, error) {
	for {
		var converted bool
		var path string
		err := f.fs.observe(func() error {
			var err error
			_, converted, err = f.fs.store.findLink(f.id)
			if err == nil && !converted {
				path, err = os.Readlink(f.fs.procPath(f.FD()))
			}
			return err
		}, f)
		if err != nil || converted {
			return nil, err
		}
		fd, err := unix.Open(filepath.Dir(path), unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		if err != nil {
			if errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ESTALE) {
				current, readErr := os.Readlink(f.fs.procPath(f.FD()))
				if readErr == nil && current != path {
					continue
				}
			}
			return nil, err
		}
		parent, err := f.fs.newFile(fd, f.readonly)
		if err != nil {
			return nil, err
		}
		name := filepath.Base(path)
		var stat unix.Statx_t
		err = parent.access(unix.S_IXUSR, func() error {
			return statx.Statx(parent.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
		})
		if err == nil && f.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
			err = unix.ESTALE
		}
		if err == nil {
			return &nameRef{parent: parent, name: name}, nil
		}
		parent.Close()
		if errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ESTALE) {
			current, readErr := os.Readlink(f.fs.procPath(f.FD()))
			if readErr == nil && current != path {
				continue
			}
		}
		return nil, err
	}
}

func (f *HostFile) linkAliasLocked(row linkCount, name string) (*HostFile, error) {
	if row.count >= int64(^uint32(0))-1 {
		return nil, unix.EMLINK
	}
	f.fs.store.state.bumpAttr(row.id.bucket())
	if err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Symlinkat(f.fs.body(row), f.FD(), name)
	}); err != nil {
		return nil, err
	}
	if err := f.fs.store.changeLink(row.id, row, row.count+1); err != nil {
		_ = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(f.FD(), name, 0)
		})
		return nil, err
	}
	return f.linkResultLocked(name)
}

func (f *HostFile) linkResultLocked(name string) (*HostFile, error) {
	var child *HostFile
	err := f.tryAccessLocked(unix.S_IXUSR, func() error {
		var err error
		child, err = f.lookupLocked(name, nil)
		return err
	})
	if err != nil && child != nil {
		child.Close()
	}
	return child, err
}

func newObjectID() (string, error) {
	var raw [16]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(raw[:]), nil
}

func (f *HostFile) prepareConvertOriginLocked(source *HostFile, origin *nameRef, name string) (string, error) {
	parent, oldName := origin.parent, origin.name
	var destStat unix.Statx_t
	destErr := f.tryAccessLocked(unix.S_IXUSR, func() error {
		return statx.Statx(f.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &destStat)
	})
	if destErr == nil {
		return "", unix.EEXIST
	}
	if !errors.Is(destErr, unix.ENOENT) {
		return "", destErr
	}
	var srcEntry *HostFile
	if err := parent.tryAccessLocked(unix.S_IXUSR, func() error {
		var lookupErr error
		srcEntry, lookupErr = parent.lookupLocked(oldName, nil)
		return lookupErr
	}); err != nil {
		return "", err
	}
	validOrigin := srcEntry.id == source.id && !srcEntry.alias
	srcEntry.Close()
	if !validOrigin {
		return "", unix.ESTALE
	}
	parentPath := parent.locator()
	if parentPath == "" {
		return "", unix.ESTALE
	}
	return parentPath, nil
}

// convertLinkLocked moves, rather than copies, the original inode into its
// bucket directory and replaces the source and target names with managed
// symlinks. Caller holds lockL2SConvert and the exclusive bucket leases of f,
// origin.parent, and source.
func (f *HostFile) convertLinkLocked(source *HostFile, origin *nameRef, name string) (*HostFile, error) {
	parent, oldName := origin.parent, origin.name
	parentPath, err := f.prepareConvertOriginLocked(source, origin, name)
	if err != nil {
		return nil, err
	}
	object, err := newObjectID()
	if err != nil {
		return nil, err
	}
	row := linkCount{object: object, id: source.id, count: 2}
	bodyPath := f.fs.body(row)
	if err := f.fs.writeL2SIntent(l2sIntent{
		parentID:   parent.id,
		bodyID:     source.id,
		parentPath: parentPath,
		oldName:    oldName,
		bodyPath:   bodyPath,
	}); err != nil {
		return nil, err
	}
	f.fs.store.state.bumpAttr(source.id.bucket())

	if err := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Renameat2(parent.FD(), oldName, unix.AT_FDCWD, bodyPath, unix.RENAME_NOREPLACE)
	}); err != nil {
		_ = f.fs.clearL2SIntent()
		return nil, err
	}
	f.fs.l2sHook("after-rename")
	rollbackMove := func(cause error) (*HostFile, error) {
		rbErr := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Renameat2(unix.AT_FDCWD, bodyPath, parent.FD(), oldName, unix.RENAME_NOREPLACE)
		})
		if rbErr == nil {
			_ = f.fs.clearL2SIntent()
		}
		return nil, cause
	}
	if err := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Symlinkat(bodyPath, parent.FD(), oldName)
	}); err != nil {
		return rollbackMove(err)
	}
	if err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Symlinkat(bodyPath, f.FD(), name)
	}); err != nil {
		_ = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(parent.FD(), oldName, 0)
		})
		return rollbackMove(err)
	}
	if err := f.fs.store.insertLink(row.id, row); err != nil {
		_ = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(f.FD(), name, 0)
		})
		_ = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(parent.FD(), oldName, 0)
		})
		return rollbackMove(err)
	}
	if err := f.fs.clearL2SIntent(); err != nil {
		return nil, f.fs.failure(err)
	}
	return f.linkResultLocked(name)
}

func (fs *Host) l2sHook(point string) {
	if fs.onL2S != nil {
		fs.onL2S(point)
	}
}

func (fs *Host) l2sIntentPath() string {
	return filepath.Join(fs.linkRoot, "l2s.intent")
}

func (fs *Host) hasL2SIntent() bool {
	_, err := os.Lstat(fs.l2sIntentPath())
	return err == nil || !errors.Is(err, os.ErrNotExist)
}

func encodeL2SIntent(intent l2sIntent) []byte {
	buf := make([]byte, l2sIntentHeaderSize+len(intent.parentPath)+len(intent.oldName)+len(intent.bodyPath))
	binary.LittleEndian.PutUint32(buf[0:4], l2sIntentMagic)
	binary.LittleEndian.PutUint64(buf[8:16], intent.parentID.dev)
	binary.LittleEndian.PutUint64(buf[16:24], intent.parentID.ino)
	binary.LittleEndian.PutUint64(buf[24:32], intent.bodyID.dev)
	binary.LittleEndian.PutUint64(buf[32:40], intent.bodyID.ino)
	binary.LittleEndian.PutUint32(buf[40:44], uint32(len(intent.parentPath)))
	binary.LittleEndian.PutUint32(buf[44:48], uint32(len(intent.oldName)))
	binary.LittleEndian.PutUint32(buf[48:52], uint32(len(intent.bodyPath)))
	off := l2sIntentHeaderSize
	off += copy(buf[off:], intent.parentPath)
	off += copy(buf[off:], intent.oldName)
	copy(buf[off:], intent.bodyPath)
	binary.LittleEndian.PutUint32(buf[4:8], crc32.Checksum(buf[8:], tableCRC))
	return buf
}

func decodeL2SIntent(data []byte) (l2sIntent, bool) {
	if len(data) < l2sIntentHeaderSize {
		return l2sIntent{}, false
	}
	if binary.LittleEndian.Uint32(data[0:4]) != l2sIntentMagic {
		return l2sIntent{}, false
	}
	if crc32.Checksum(data[8:], tableCRC) != binary.LittleEndian.Uint32(data[4:8]) {
		return l2sIntent{}, false
	}
	parentLen := uint64(binary.LittleEndian.Uint32(data[40:44]))
	oldNameLen := uint64(binary.LittleEndian.Uint32(data[44:48]))
	bodyLen := uint64(binary.LittleEndian.Uint32(data[48:52]))
	if uint64(l2sIntentHeaderSize)+parentLen+oldNameLen+bodyLen != uint64(len(data)) {
		return l2sIntent{}, false
	}
	off := uint64(l2sIntentHeaderSize)
	parentPath := string(data[off : off+parentLen])
	off += parentLen
	oldName := string(data[off : off+oldNameLen])
	off += oldNameLen
	bodyPath := string(data[off : off+bodyLen])
	if !filepath.IsAbs(parentPath) || !filepath.IsAbs(bodyPath) || !validEntryName(oldName) {
		return l2sIntent{}, false
	}
	return l2sIntent{
		parentID:   fileID{dev: binary.LittleEndian.Uint64(data[8:16]), ino: binary.LittleEndian.Uint64(data[16:24])},
		bodyID:     fileID{dev: binary.LittleEndian.Uint64(data[24:32]), ino: binary.LittleEndian.Uint64(data[32:40])},
		parentPath: parentPath,
		oldName:    oldName,
		bodyPath:   bodyPath,
	}, true
}

func syncDir(path string) error {
	fd, err := unix.Open(path, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_CLOEXEC, 0)
	if err != nil {
		return err
	}
	err = unix.Fsync(fd)
	_ = unix.Close(fd)
	return err
}

func (fs *Host) writeL2SIntent(intent l2sIntent) error {
	payload := encodeL2SIntent(intent)
	path := fs.l2sIntentPath()
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	if _, err := file.Write(payload); err != nil {
		_ = file.Close()
		_ = os.Remove(path)
		return err
	}
	if err := file.Sync(); err != nil {
		_ = file.Close()
		_ = os.Remove(path)
		return err
	}
	if err := file.Close(); err != nil {
		_ = os.Remove(path)
		return err
	}
	if err := syncDir(fs.linkRoot); err != nil {
		_ = os.Remove(path)
		return err
	}
	return nil
}

func (fs *Host) clearL2SIntent() error {
	err := os.Remove(fs.l2sIntentPath())
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	return syncDir(fs.linkRoot)
}

// recoverL2SIntentLocked rolls back an interrupted first-time l2s conversion
// whose original entry was moved into its bucket before Symlinkat ran.
// Caller holds fs.l2sMu and fs.store.state.flock(LOCK_EX) with no bucket locks.
// It reports whether a file was moved back (recovered), whether an intent file
// existed and was removed (cleaned), and whether a bucket lock was contended
// when tryOnly is true (busy).
func (fs *Host) recoverL2SIntentLocked(tryOnly bool) (recovered, cleaned, busy bool, err error) {
	data, err := os.ReadFile(fs.l2sIntentPath())
	if errors.Is(err, os.ErrNotExist) {
		return false, false, false, nil
	}
	if err != nil {
		return false, false, false, err
	}
	intent, ok := decodeL2SIntent(data)
	if !ok {
		return false, true, false, fs.clearL2SIntent()
	}
	bodyBucket, managed := fs.bodyIndex(intent.bodyPath)
	if !managed || intent.bodyID.bucket() != bodyBucket {
		return false, true, false, fs.clearL2SIntent()
	}
	held := []uint8{bodyBucket, intent.parentID.bucket()}
	for {
		var unlock func()
		if tryOnly {
			var acquired bool
			unlock, acquired, err = fs.tryAcquireBuckets(held...)
			if err != nil {
				return false, false, false, err
			}
			if !acquired {
				return false, false, true, nil
			}
		} else {
			unlock, err = fs.acquireBuckets(true, held...)
			if err != nil {
				return false, false, false, err
			}
		}
		moved, applyErr := fs.applyL2SIntentLocked(intent, held)
		unlock()
		var orderErr bucketLockOrderError
		if !errors.As(applyErr, &orderErr) {
			if applyErr != nil {
				return false, false, false, applyErr
			}
			return moved, true, false, nil
		}
		held = append(held, orderErr.bucket)
	}
}

// applyL2SIntentLocked inspects an interrupted l2s intent under exclusive
// leases for held (covering bodyBucket, parentBucket, and any restricted
// ancestors) and moves bodyPath back to oldName if oldName is absent.
func (fs *Host) applyL2SIntentLocked(intent l2sIntent, held []uint8) (bool, error) {
	parentBucket := intent.parentID.bucket()
	if fs.store.state.dacPending(parentBucket) {
		if _, err := fs.restoreDACLocked(parentBucket, held); err != nil {
			return false, err
		}
	}
	var bodyStat unix.Statx_t
	if err := statx.Statx(unix.AT_FDCWD, intent.bodyPath, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &bodyStat); err != nil {
		if errors.Is(err, unix.ENOENT) {
			return false, fs.clearL2SIntent()
		}
		return false, err
	}
	actualBodyID := fileID{unix.Mkdev(bodyStat.Dev_major, bodyStat.Dev_minor), bodyStat.Ino}
	if actualBodyID != intent.bodyID {
		return false, fs.clearL2SIntent()
	}
	// If insertLink already committed this body to the metadata table, a
	// surviving alias owns bodyPath (even if oldName was later unlinked);
	// never move bodyPath back over oldName and break live hardlinks.
	_, linked, err := fs.store.findLink(intent.bodyID)
	if err != nil {
		return false, err
	}
	if linked {
		return false, fs.clearL2SIntent()
	}
	parent, err := fs.openRestrictedPath(intent.parentPath, held)
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ENOTDIR) {
		return false, fs.clearL2SIntent()
	}
	if err != nil {
		return false, err
	}
	defer parent.Close()
	if parent.id != intent.parentID || parent.fileType != unix.S_IFDIR {
		return false, fs.clearL2SIntent()
	}
	var oldStat unix.Statx_t
	oldErr := parent.tryAccessLocked(unix.S_IXUSR, func() error {
		return statx.Statx(parent.FD(), intent.oldName, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &oldStat)
	})
	if oldErr == nil {
		return false, fs.clearL2SIntent()
	}
	if !errors.Is(oldErr, unix.ENOENT) {
		return false, oldErr
	}
	moveErr := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Renameat2(unix.AT_FDCWD, intent.bodyPath, parent.FD(), intent.oldName, unix.RENAME_NOREPLACE)
	})
	if errors.Is(moveErr, unix.EEXIST) || errors.Is(moveErr, unix.ENOENT) {
		return false, fs.clearL2SIntent()
	}
	if moveErr != nil {
		return false, moveErr
	}
	fs.store.state.bumpAttr(intent.bodyID.bucket())
	fs.store.state.bumpRenameEpoch()
	fs.store.state.bumpL2SConvertSeq()
	return true, fs.clearL2SIntent()
}
