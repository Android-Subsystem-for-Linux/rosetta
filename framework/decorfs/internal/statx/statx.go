//go:build linux || android

// Package statx wraps statx(2) with an fstatat(2) fallback for Android API < 30
// and kernels lacking statx(2).
package statx

import (
	"errors"

	"golang.org/x/sys/unix"
)

// Statx calls statx(2) when permitted by the host platform, falling back to
// fstatat(2) on Android API < 30 or kernels without statx(2). The fallback
// populates only real basic statistics and never fabricates a birth time.
func Statx(dirfd int, path string, flags, mask int, result *unix.Statx_t) error {
	if statxAllowed {
		if err := unix.Statx(dirfd, path, flags, mask, result); !errors.Is(err, unix.ENOSYS) {
			return err
		}
	}
	return statxFromStat(dirfd, path, flags, mask, result)
}

func statxFromStat(dirfd int, path string, flags, mask int, result *unix.Statx_t) error {
	const syncFlags = unix.AT_STATX_FORCE_SYNC | unix.AT_STATX_DONT_SYNC
	const validFlags = unix.AT_EMPTY_PATH | unix.AT_SYMLINK_NOFOLLOW | unix.AT_NO_AUTOMOUNT | syncFlags
	if flags&^validFlags != 0 || flags&syncFlags == syncFlags || uint32(mask)&unix.STATX__RESERVED != 0 {
		return unix.EINVAL
	}
	if result == nil {
		return unix.EFAULT
	}
	var st unix.Stat_t
	if err := unix.Fstatat(dirfd, path, &st, flags&^syncFlags); err != nil {
		return err
	}
	*result = unix.Statx_t{
		Mask:       unix.STATX_BASIC_STATS,
		Blksize:    uint32(st.Blksize),
		Nlink:      uint32(st.Nlink), //nolint:unconvert // unix.Stat_t.Nlink is uint64 on amd64 and uint32 on arm64.
		Uid:        st.Uid,
		Gid:        st.Gid,
		Mode:       uint16(st.Mode),
		Ino:        st.Ino,
		Size:       uint64(st.Size),
		Blocks:     uint64(st.Blocks),
		Dev_major:  unix.Major(st.Dev),
		Dev_minor:  unix.Minor(st.Dev),
		Rdev_major: unix.Major(st.Rdev),
		Rdev_minor: unix.Minor(st.Rdev),
		Atime:      unix.StatxTimestamp{Sec: st.Atim.Sec, Nsec: uint32(st.Atim.Nsec)},
		Mtime:      unix.StatxTimestamp{Sec: st.Mtim.Sec, Nsec: uint32(st.Mtim.Nsec)},
		Ctime:      unix.StatxTimestamp{Sec: st.Ctim.Sec, Nsec: uint32(st.Ctim.Nsec)},
	}
	return nil
}
