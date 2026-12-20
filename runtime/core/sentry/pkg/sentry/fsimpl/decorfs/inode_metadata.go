//go:build linux || android

package decorfs

import (
	hostdecorfs "github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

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

// setHostStatLocked keeps truncation serialized with mapped-page writeback.
// The caller holds metadataMu; partial failures still publish a completed resize.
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
	if resize {
		i.dataMu.Lock()
	}
	failed, err := i.host.file.SetStat(&opts, clearPrivs)
	i.handleMu.RUnlock()
	if opts.Mask&hostdecorfs.SetStatMode != 0 {
		stat.Mask |= linux.STATX_MODE
		stat.Mode = uint16(opts.Mode)
	}
	if resize {
		if failed&hostdecorfs.SetStatSize == 0 {
			i.updateSizeAndUnlockDataMuLocked(stat.Size) // +checklocksforce: resize holds dataMu.
		} else {
			i.dataMu.Unlock() // +checklocksforce: resize holds dataMu.
		}
	}
	if err != nil {
		return err
	}
	return i.host.updateMetadataLocked(noHandle) // +checklocksforce: caller holds metadataMu.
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
