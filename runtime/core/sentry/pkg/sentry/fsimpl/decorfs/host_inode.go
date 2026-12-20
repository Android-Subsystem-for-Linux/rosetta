//go:build linux || android

// Copyright 2022 The gVisor Authors.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

package decorfs

import (
	"fmt"
	"path/filepath"

	hostdecorfs "github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/socket/unix/transport"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// hostInode is an decorfs inode backed by a pinned HostFile. Host FDs are
// reopened by name from the parent during restore.
//
// +stateify savable
type hostInode struct {
	inode
	file *hostdecorfs.HostFile `state:"nosave"`
}

// newHostDentry serves two purposes:
//  1. newHostDentry creates a new dentry representing the given file. The dentry
//     initially has no references, but is not cached; it is the caller's
//     responsibility to set the dentry's reference count and/or call
//     dentry.checkCachingLocked() as appropriate.
//  2. newHostDentry checks if there is a corresponding inode in the cache.
//     If not, it creates a new inode representing the given file.
//
// newHostDentry consumes file.
func (fs *filesystem) newHostDentry(file *hostdecorfs.HostFile) (*dentry, error) {
	var stat unix.Statx_t
	hasXattrs, epoch, err := file.StatWithHint(file.FD(), &stat)
	if err != nil {
		log.Warningf("failed to stat FD %d: %v", file.FD(), err)
		file.Close()
		return nil, err
	}
	if err := checkSupportedFileType(uint32(stat.Mode)); err != nil {
		log.Warningf("checkSupportedFileType() failed for FD %d with mode %#o: %v", file.FD(), stat.Mode, err)
		file.Close()
		return nil, err
	}
	isDir := uint32(stat.Mode)&linux.FileTypeMask == linux.ModeDirectory
	inoKey := inoKeyFromUnixStatx(&stat)

	// Common case. Performance hack which is used to allocate the dentry
	// and its inode together in the heap. This will help reduce allocations and memory
	// fragmentation. This is more cache friendly too.
	// Obviously in case of hard link and if the inode already exists,
	// we just reuse the inode and heap allocate just the dentry struct.
	temp := struct {
		d dentry
		i hostInode
	}{}
	// Force new inode creation for directory inodes to avoid hard-linking directories.
	// This also avoids a correctness issue when a directory is bind-mounted on the host:
	// different paths (e.g., /mnt/ and /mnt/a/b/c if /mnt/a/b/c is a bind mount of /mnt/)
	// can return the same device ID and inode number from a stat call.
	temp.d.inode = fs.getOrCreateInode(inoKey /* dontCache = */, isDir,
		file.Close,
		func() *inode { return temp.i.initHost(fs, file, &stat, inoKey, hasXattrs, epoch) })

	temp.d.init()
	// If this dentry adopted a cached inode that already carries a bound-socket
	// endpoint (a hard link to, or re-walk of, an existing bound socket), hold
	// the extra reference that dentry.refs keeps for endpoint-bearing dentries.
	// The bind path takes this reference itself, over a fresh inode.
	if temp.d.inode.endpoint != nil {
		temp.d.IncRef()
	}
	fs.syncMu.Lock()
	fs.syncableDentries.PushBack(&temp.d.syncableListEntry)
	fs.syncMu.Unlock()
	return &temp.d, nil
}

// initHost runs before the inode is published.
func (i *hostInode) initHost(fs *filesystem, file *hostdecorfs.HostFile, stat *unix.Statx_t, key inoKey, hasXattrs bool, epoch uint32) *inode {
	*i = hostInode{
		inode: inode{
			fs:           fs,
			inoKey:       key,
			ino:          fs.inoFromKey(key),
			rdevMajor:    stat.Rdev_major,
			rdevMinor:    stat.Rdev_minor,
			mode:         atomicbitops.FromUint32(uint32(stat.Mode)),
			uid:          atomicbitops.FromUint32(stat.Uid),
			gid:          atomicbitops.FromUint32(stat.Gid),
			blockSize:    atomicbitops.FromUint32(uint32(hostarch.PageSize)),
			attrEpoch:    atomicbitops.FromUint32(epoch),
			xattrsLoaded: !hasXattrs,
		},
		file: file,
	}
	i.init(i)
	inode := &i.inode
	if stat.Mask&linux.STATX_SIZE != 0 {
		inode.size = atomicbitops.FromUint64(stat.Size)
	}
	if stat.Blksize != 0 {
		inode.blockSize = atomicbitops.FromUint32(stat.Blksize)
	}
	if stat.Mask&linux.STATX_ATIME != 0 {
		inode.atime = atomicbitops.FromInt64(dentryTimestamp(stat.Atime))
	} else {
		inode.atime = atomicbitops.FromInt64(fs.clock.Now().Nanoseconds())
	}
	if stat.Mask&linux.STATX_MTIME != 0 {
		inode.mtime = atomicbitops.FromInt64(dentryTimestamp(stat.Mtime))
	} else {
		inode.mtime = atomicbitops.FromInt64(fs.clock.Now().Nanoseconds())
	}
	if stat.Mask&linux.STATX_CTIME != 0 {
		inode.ctime = atomicbitops.FromInt64(dentryTimestamp(stat.Ctime))
	} else {
		// Approximate ctime with mtime if ctime isn't available.
		inode.ctime = atomicbitops.FromInt64(inode.mtime.Load())
	}
	if stat.Mask&linux.STATX_BTIME != 0 {
		inode.btime = atomicbitops.FromInt64(dentryTimestamp(stat.Btime))
		inode.btimeValid = atomicbitops.FromBool(true)
	}
	if stat.Mask&linux.STATX_NLINK != 0 {
		inode.nlink = atomicbitops.FromUint32(stat.Nlink)
	} else {
		if inode.fileType() == linux.ModeDirectory {
			inode.nlink = atomicbitops.FromUint32(2)
		} else {
			inode.nlink = atomicbitops.FromUint32(1)
		}
	}
	return inode
}

// Precondition: fs.renameMu is locked.
func (i *hostInode) openHandle(flags uint32) (handle, error) {
	fd, err := i.file.Open(flags)
	if err != nil {
		return noHandle, err
	}
	return handle{fd: int32(fd)}, nil
}

// +checklocks:i.metadataMu
func (i *hostInode) updateMetadataLocked(h handle) error {
	handleMuRLocked := false
	if h.fd < 0 {
		// Use open FDs in preference to the control FD. Control FDs may be opened
		// with O_PATH. This may be significantly more efficient in some
		// implementations. Prefer a writable FD over a readable one since some
		// filesystem implementations may update a writable FD's metadata after
		// writes, without making metadata updates immediately visible to read-only
		// FDs representing the same file.
		i.handleMu.RLock()
		switch {
		case i.writeFD.RacyLoad() >= 0:
			h.fd = i.writeFD.RacyLoad()
			handleMuRLocked = true
		case i.readFD.RacyLoad() >= 0:
			h.fd = i.readFD.RacyLoad()
			handleMuRLocked = true
		default:
			h.fd = int32(i.file.FD())
			i.handleMu.RUnlock()
		}
	}

	var stat unix.Statx_t
	hasXattrs, epoch, err := i.file.StatWithHint(int(h.fd), &stat)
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

// updateMetadataFromStatxLocked is called to update d's metadata after an update
// from the host filesystem.
// +checklocks:i.inode.metadataMu
func (i *hostInode) updateMetadataFromStatxLocked(stat *unix.Statx_t) {
	if got, want := uint32(stat.Mode)&unix.S_IFMT, i.fileType(); got != want {
		panic(fmt.Sprintf("hostInode file type changed from %#o to %#o", want, got))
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

// Precondition: fs.renameMu is locked if d is a socket.
// Preconditions:
//   - i.handleMu is locked.
//   - fs.renameMu is locked.
func (i *hostInode) getHostChild(name string) (*dentry, error) {
	file, err := i.file.Lookup(name)
	if err != nil {
		return nil, err
	}
	return i.fs.newHostDentry(file)
}

func (i *hostInode) mknod(ctx context.Context, name string, creds *auth.Credentials, opts *vfs.MknodOptions, d *dentry) (*dentry, error) {
	if _, ok := opts.Endpoint.(transport.HostBoundEndpoint); ok {
		return i.bindAt(ctx, name, creds, opts, d)
	}
	file, err := i.file.Mknod(name, uint32(opts.Mode), uint32(creds.FilesystemKUID), uint32(creds.FilesystemKGID), opts.DevMinor, opts.DevMajor)
	if err != nil {
		return nil, err
	}
	return i.fs.newHostDentry(file)
}

// Precondition: opts.Endpoint != nil and is transport.HostBoundEndpoint type.
func (i *hostInode) bindAt(ctx context.Context, name string, creds *auth.Credentials, opts *vfs.MknodOptions, d *dentry) (*dentry, error) {
	sockType := opts.Endpoint.(transport.Endpoint).Type()
	file, bound, err := bindSocket(i.file, i.fs.hostUDS, name, sockType, opts.Mode, creds.FilesystemKUID, creds.FilesystemKGID)
	if err != nil {
		return nil, err
	}
	hbep := opts.Endpoint.(transport.HostBoundEndpoint)
	if err := hbep.SetBoundSocketFD(ctx, bound); err != nil {
		dev, ino := file.ID()
		cleanupErr := i.file.UnlinkIfSame(name, dev, ino, 0)
		file.Close()
		if cleanupErr != nil {
			log.Warningf("error unlinking socket %q after bind failure: %v", filepath.Join(genericDebugPathname(i.fs, d), name), cleanupErr)
		}
		return nil, err
	}
	child, err := i.fs.newHostDentry(file)
	if err != nil {
		hbep.ResetBoundSocketFD(ctx)
		return nil, err
	}
	child.inode.endpoint = opts.Endpoint
	child.IncRef()
	return child, nil
}

// Precondition: i.fs.renameMu must be locked.
func (i *hostInode) link(target *dentry, name string) (*dentry, error) {
	file, err := i.file.Link(target.inode.host.file, name)
	if err != nil {
		return nil, err
	}
	return i.fs.newHostDentry(file)
}

func (i *hostInode) mkdir(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, createDentry bool) (*dentry, error) {
	file, err := i.file.Mkdir(name, uint32(mode), uint32(uid), uint32(gid))
	if err != nil {
		return nil, err
	}
	if !createDentry {
		file.Close()
		return nil, nil
	}
	return i.fs.newHostDentry(file)
}

func (i *hostInode) symlink(name, target string, creds *auth.Credentials) (*dentry, error) {
	file, err := i.file.Symlink(name, target, uint32(creds.FilesystemKUID), uint32(creds.FilesystemKGID))
	if err != nil {
		return nil, err
	}
	return i.fs.newHostDentry(file)
}

func (i *hostInode) openCreate(name string, accessFlags uint32, mode linux.FileMode, uid auth.KUID, gid auth.KGID, createDentry bool) (*dentry, handle, error) {
	file, fd, err := i.file.Create(name, accessFlags, uint32(mode), uint32(uid), uint32(gid))
	if err != nil {
		return nil, noHandle, err
	}
	if !createDentry {
		file.Close()
		return nil, handle{fd: int32(fd)}, nil
	}
	child, err := i.fs.newHostDentry(file)
	if err != nil {
		_ = unix.Close(fd)
		return nil, noHandle, err
	}
	return child, handle{fd: int32(fd)}, nil
}

func (i *hostInode) getDirentsLocked(recordDirent func(name string, key inoKey, dType uint8)) error {
	entries, err := i.file.ReadDir(int(i.readFD.RacyLoad()))
	if err != nil {
		return err
	}
	for _, e := range entries {
		stat := unix.Statx_t{Ino: e.Ino, Dev_major: unix.Major(e.Dev), Dev_minor: unix.Minor(e.Dev)}
		recordDirent(e.Name, inoKeyFromUnixStatx(&stat), e.Type)
	}
	return nil
}

// Precondition: fs.renameMu is locked.
func (i *hostInode) connect(sockType linux.SockType) (int, error) {
	return connectSocket(i.file, i.fs.hostUDS, sockType)
}

func checkSupportedFileType(mode uint32) error {
	switch mode & unix.S_IFMT {
	case unix.S_IFREG, unix.S_IFDIR, unix.S_IFLNK, unix.S_IFCHR, unix.S_IFSOCK, unix.S_IFIFO:
		return nil

	default:
		return unix.EPERM
	}
}
