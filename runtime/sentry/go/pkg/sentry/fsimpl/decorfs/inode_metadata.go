//go:build linux || android

package decorfs

import (
	"fmt"

	hostdecorfs "github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// +checklocks:i.metadataMu
func (i *inode) updateMetadataLocked(fd int32) error {
	handleMuRLocked := false
	if fd < 0 {
		// Prefer open FDs over the O_PATH control FD, and prefer a writable FD
		// over a readable one so recent writes are visible immediately.
		i.handleMu.RLock()
		switch {
		case i.writeFD.RacyLoad() >= 0:
			fd = i.writeFD.RacyLoad()
			handleMuRLocked = true
		case i.readFD.RacyLoad() >= 0:
			fd = i.readFD.RacyLoad()
			handleMuRLocked = true
		default:
			fd = int32(i.file.FD())
			i.handleMu.RUnlock()
		}
	}

	var stat unix.Statx_t
	hasXattrs, epoch, err := i.file.StatWithHint(int(fd), &stat)
	if handleMuRLocked {
		// handleMu must be released before updateMetadataFromStatxLocked().
		i.handleMu.RUnlock() // +checklocksforce: complex case.
	}
	if err != nil {
		return err
	}
	i.updateMetadataFromStatxLocked(&stat)
	i.attrEpoch.Store(epoch)
	i.xattrsLoaded = !hasXattrs
	i.xattrs = nil
	return nil
}

// updateMetadataFromStatxLocked updates cached metadata after a host statx.
// +checklocks:i.metadataMu
func (i *inode) updateMetadataFromStatxLocked(stat *unix.Statx_t) {
	if got, want := uint32(stat.Mode)&unix.S_IFMT, i.fileType(); got != want {
		panic(fmt.Sprintf("decorfs.inode file type changed from %#o to %#o", want, got))
	}
	if stat.Mask&linux.STATX_MODE != 0 {
		i.mode.Store(uint32(stat.Mode))
	}
	if stat.Mask&linux.STATX_UID != 0 {
		i.uid.Store(stat.Uid)
	}
	if stat.Mask&linux.STATX_GID != 0 {
		i.gid.Store(stat.Gid)
	}
	if stat.Blksize != 0 {
		i.blockSize.Store(stat.Blksize)
	}
	if stat.Mask&linux.STATX_ATIME != 0 {
		i.atime.Store(dentryTimestamp(stat.Atime))
	}
	if stat.Mask&linux.STATX_MTIME != 0 {
		i.mtime.Store(dentryTimestamp(stat.Mtime))
	}
	if stat.Mask&linux.STATX_CTIME != 0 {
		i.ctime.Store(dentryTimestamp(stat.Ctime))
	}
	if stat.Mask&linux.STATX_BTIME != 0 {
		i.btime.Store(dentryTimestamp(stat.Btime))
		i.btimeValid.Store(true)
	} else {
		i.btimeValid.Store(false)
	}
	if stat.Mask&linux.STATX_NLINK != 0 {
		i.nlink.Store(stat.Nlink)
	}
	if stat.Mask&linux.STATX_SIZE != 0 {
		i.updateSizeLocked(stat.Size)
	}
}

// Precondition: fs.renameMu is locked.
func (d *dentry) setStat(ctx context.Context, creds *auth.Credentials, opts *vfs.SetStatOptions, mnt *vfs.Mount) error {
	stat := &opts.Stat
	if stat.Mask == 0 {
		return nil
	}
	if stat.Mask&^(linux.STATX_MODE|linux.STATX_UID|linux.STATX_GID|linux.STATX_ATIME|linux.STATX_MTIME|linux.STATX_SIZE) != 0 {
		return linuxerr.EPERM
	}
	if !d.inode.isSynthetic() {
		if err := d.inode.refreshIfNeeded(ctx); err != nil {
			return err
		}
	}
	mode := linux.FileMode(d.inode.mode.Load())
	if err := vfs.CheckSetStat(ctx, creds, opts, mode, nil, auth.KUID(d.inode.uid.Load()), auth.KGID(d.inode.gid.Load())); err != nil {
		return err
	}
	if opts.NeedWritePerm {
		if err := d.inode.writeCount.CheckWrite(); err != nil {
			return err
		}
	}
	if err := mnt.CheckBeginWrite(); err != nil {
		return err
	}
	defer mnt.EndWrite()
	if stat.Mask&linux.STATX_SIZE != 0 {
		switch mode.FileType() {
		case linux.S_IFREG:
		case linux.S_IFDIR:
			return linuxerr.EISDIR
		default:
			return linuxerr.EINVAL
		}
	}
	d.inode.metadataMu.Lock()
	defer d.inode.metadataMu.Unlock()
	if d.inode.isSynthetic() {
		d.inode.setSyntheticStatLocked(stat, opts.ClearPrivs)
		return nil
	}
	return d.inode.setHostStatLocked(stat, opts.ClearPrivs)
}

// setHostStatLocked updates host metadata under metadataMu; partial failures
// still publish a completed resize.
func (i *inode) setHostStatLocked(stat *linux.Statx, clearPrivs bool) error {
	resize := stat.Mask&linux.STATX_SIZE != 0
	opts := hostdecorfs.SetStatOptions{
		Mode:  uint32(stat.Mode),
		UID:   stat.UID,
		GID:   stat.GID,
		Size:  stat.Size,
		Atime: unix.Timespec{Sec: stat.Atime.Sec, Nsec: int64(stat.Atime.Nsec)},
		Mtime: unix.Timespec{Sec: stat.Mtime.Sec, Nsec: int64(stat.Mtime.Nsec)},
	}
	if stat.Mask&linux.STATX_MODE != 0 {
		opts.Mask |= hostdecorfs.SetStatMode
	}
	if stat.Mask&linux.STATX_UID != 0 {
		opts.Mask |= hostdecorfs.SetStatUID
	}
	if stat.Mask&linux.STATX_GID != 0 {
		opts.Mask |= hostdecorfs.SetStatGID
	}
	if resize {
		opts.Mask |= hostdecorfs.SetStatSize
	}
	if stat.Mask&linux.STATX_ATIME != 0 {
		opts.Mask |= hostdecorfs.SetStatAtime
	}
	if stat.Mask&linux.STATX_MTIME != 0 {
		opts.Mask |= hostdecorfs.SetStatMtime
	}
	i.handleMu.RLock()
	failed, err := i.file.SetStat(&opts, clearPrivs)
	i.handleMu.RUnlock()
	if opts.Mask&hostdecorfs.SetStatMode != 0 {
		stat.Mask |= linux.STATX_MODE
		stat.Mode = uint16(opts.Mode)
	}
	if resize && failed&hostdecorfs.SetStatSize == 0 {
		i.updateSizeLocked(stat.Size)
	}
	if err != nil {
		return err
	}
	return i.updateMetadataLocked(-1) // +checklocksforce: caller holds metadataMu.
}

// Precondition: i.metadataMu is locked.
func (i *inode) setSyntheticStatLocked(stat *linux.Statx, clearPrivs bool) {
	mode := i.mode.Load()
	if stat.Mask&linux.STATX_MODE != 0 {
		mode = i.fileType() | uint32(stat.Mode)&0o7777
	}
	if clearPrivs {
		mode = vfs.ClearSUIDAndSGID(mode)
	}
	i.mode.Store(mode)
	if stat.Mask&linux.STATX_UID != 0 {
		i.uid.Store(stat.UID)
	}
	if stat.Mask&linux.STATX_GID != 0 {
		i.gid.Store(stat.GID)
	}
	now := i.fs.clock.Now().Nanoseconds()
	if stat.Mask&linux.STATX_ATIME != 0 && stat.Atime.Nsec != linux.UTIME_OMIT {
		if stat.Atime.Nsec == linux.UTIME_NOW {
			stat.Atime = linux.NsecToStatxTimestamp(now)
		}
		i.atime.Store(stat.Atime.ToNsec())
	}
	if stat.Mask&linux.STATX_MTIME != 0 && stat.Mtime.Nsec != linux.UTIME_OMIT {
		if stat.Mtime.Nsec == linux.UTIME_NOW {
			stat.Mtime = linux.NsecToStatxTimestamp(now)
		}
		i.mtime.Store(stat.Mtime.ToNsec())
	}
	i.ctime.Store(now)
}
