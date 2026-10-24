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

package appfs

import (
	"fmt"
	"path/filepath"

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

// newDirectfsDentry serves two purposes:
//  1. newDirectfsDentry creates a new dentry representing the given file. The dentry
//     initially has no references, but is not cached; it is the caller's
//     responsibility to set the dentry's reference count and/or call
//     dentry.checkCachingLocked() as appropriate.
//  2. newDirectfsDentry checks if there is a corresponding inode in the cache.
//     If not, it creates a new inode representing the given file.
//
// newDirectfsDentry takes ownership of controlFD
// directfsInode is an appfs inode backed by a pinned hostFile.
type directfsInode struct {
	inode
	controlFD   int
	backendFile BackendFile `state:"nosave"`
}

// newDirectfsDentryWithFile consumes the control FD through file, if provided.
func (fs *filesystem) newDirectfsDentryWithFile(controlFD int, file BackendFile) (*dentry, error) {
	closeFD := func() {
		if file != nil {
			file.Close()
		} else {
			_ = unix.Close(controlFD)
		}
	}
	var stat unix.Statx_t
	var err error
	if file != nil {
		err = file.Stat(controlFD, &stat)
	} else {
		err = unix.Statx(controlFD, "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS|unix.STATX_BTIME, &stat)
	}
	if err != nil {
		log.Warningf("failed to stat FD %d: %v", controlFD, err)
		closeFD()
		return nil, err
	}
	if err := checkSupportedFileType(uint32(stat.Mode)); err != nil {
		log.Warningf("checkSupportedFileType() failed for controlFD %d with mode %#o: %v", controlFD, stat.Mode, err)
		closeFD()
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
		i directfsInode
	}{}
	// Force new inode creation for directory inodes to avoid hard-linking directories.
	// This also avoids a correctness issue when a directory is bind-mounted on the host:
	// different paths (e.g., /mnt/ and /mnt/a/b/c if /mnt/a/b/c is a bind mount of /mnt/)
	// can return the same device ID and inode number from a stat call.
	temp.d.inode = fs.getOrCreateInode(inoKey /* dontCache = */, isDir,
		closeFD,
		func() *inode {
			temp.i = directfsInode{
				inode: inode{
					fs:        fs,
					inoKey:    inoKey,
					ino:       fs.inoFromKey(inoKey),
					rdevMajor: stat.Rdev_major,
					rdevMinor: stat.Rdev_minor,
					mode:      atomicbitops.FromUint32(uint32(stat.Mode)),
					uid:       atomicbitops.FromUint32(uint32(fs.opts.dfltuid)),
					gid:       atomicbitops.FromUint32(uint32(fs.opts.dfltgid)),
					blockSize: atomicbitops.FromUint32(hostarch.PageSize),
					readFD:    atomicbitops.FromInt32(-1),
					writeFD:   atomicbitops.FromInt32(-1),
					mmapFD:    atomicbitops.FromInt32(-1),
				},
				controlFD:   controlFD,
				backendFile: file,
			}
			temp.i.inode.init(&temp.i)
			inode := &temp.i.inode
			if stat.Mask&linux.STATX_UID != 0 {
				inode.uid = atomicbitops.FromUint32(stat.Uid)
			}
			if stat.Mask&linux.STATX_GID != 0 {
				inode.gid = atomicbitops.FromUint32(stat.Gid)
			}
			if stat.Mask&linux.STATX_SIZE != 0 {
				inode.size = atomicbitops.FromUint64(stat.Size)
			}
			if stat.Blksize != 0 {
				inode.blockSize = atomicbitops.FromUint32(stat.Blksize)
			}
			if stat.Mask&linux.STATX_ATIME != 0 {
				inode.atime = atomicbitops.FromInt64(dentryTimestampFromUnix(stat.Atime))
			} else {
				inode.atime = atomicbitops.FromInt64(fs.clock.Now().Nanoseconds())
			}
			if stat.Mask&linux.STATX_MTIME != 0 {
				inode.mtime = atomicbitops.FromInt64(dentryTimestampFromUnix(stat.Mtime))
			} else {
				inode.mtime = atomicbitops.FromInt64(fs.clock.Now().Nanoseconds())
			}
			if stat.Mask&linux.STATX_CTIME != 0 {
				inode.ctime = atomicbitops.FromInt64(dentryTimestampFromUnix(stat.Ctime))
			} else {
				// Approximate ctime with mtime if ctime isn't available.
				inode.ctime = atomicbitops.FromInt64(inode.mtime.Load())
			}
			if stat.Mask&linux.STATX_BTIME != 0 {
				inode.btime = atomicbitops.FromInt64(dentryTimestampFromUnix(stat.Btime))
				inode.btimeValid = atomicbitops.FromBool(true)
			}
			if stat.Mask&linux.STATX_NLINK != 0 {
				inode.nlink = atomicbitops.FromUint32(stat.Nlink)
			} else {
				if isDir {
					inode.nlink = atomicbitops.FromUint32(2)
				} else {
					inode.nlink = atomicbitops.FromUint32(1)
				}
			}
			return inode
		})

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

// Precondition: fs.renameMu is locked.
func (i *directfsInode) openHandle(ctx context.Context, flags uint32, d *dentry) (handle, error) {
	if i.backendFile == nil {
		return noHandle, unix.EIO
	}
	fd, err := i.backendFile.Open(flags)
	if err != nil {
		return noHandle, err
	}
	return handle{fd: int32(fd)}, nil
}

// +checklocks:i.metadataMu
func (i *directfsInode) updateMetadataLocked(h handle) error {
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
			h.fd = int32(i.controlFD)
			i.handleMu.RUnlock()
		}
	}

	var stat unix.Statx_t
	var err error
	if i.backendFile != nil {
		err = i.backendFile.Stat(int(h.fd), &stat)
	} else {
		err = unix.Statx(int(h.fd), "", unix.AT_EMPTY_PATH, unix.STATX_BASIC_STATS|unix.STATX_BTIME, &stat)
	}
	if handleMuRLocked {
		// handleMu must be released before updateMetadataFromStatxLocked().
		i.handleMu.RUnlock() // +checklocksforce: complex case.
	}
	if err != nil {
		return err
	}
	i.updateMetadataFromStatxLocked(&stat)
	return nil
}

// updateMetadataFromStatxLocked is called to update d's metadata after an update
// from the remote filesystem.
// +checklocks:i.inode.metadataMu
func (i *directfsInode) updateMetadataFromStatxLocked(stat *unix.Statx_t) {
	if got, want := uint32(stat.Mode)&unix.S_IFMT, i.inode.fileType(); got != want {
		panic(fmt.Sprintf("directfsInode file type changed from %#o to %#o", want, got))
	}
	if stat.Mask&linux.STATX_MODE != 0 {
		i.inode.mode.Store(uint32(stat.Mode))
	}
	if stat.Mask&linux.STATX_UID != 0 {
		i.inode.uid.Store(stat.Uid)
	}
	if stat.Mask&linux.STATX_GID != 0 {
		i.inode.gid.Store(stat.Gid)
	}
	if stat.Blksize != 0 {
		i.inode.blockSize.Store(stat.Blksize)
	}
	// Don't override newer client-defined timestamps with old server-defined
	// ones.
	if stat.Mask&linux.STATX_ATIME != 0 && i.inode.atimeDirty.Load() == 0 {
		i.inode.atime.Store(dentryTimestampFromUnix(stat.Atime))
	}
	if stat.Mask&linux.STATX_MTIME != 0 && i.inode.mtimeDirty.Load() == 0 {
		i.inode.mtime.Store(dentryTimestampFromUnix(stat.Mtime))
	}
	if stat.Mask&linux.STATX_CTIME != 0 {
		i.inode.ctime.Store(dentryTimestampFromUnix(stat.Ctime))
	}
	if stat.Mask&linux.STATX_BTIME != 0 {
		i.inode.btime.Store(dentryTimestampFromUnix(stat.Btime))
		i.inode.btimeValid.Store(true)
	} else {
		i.inode.btimeValid.Store(false)
	}
	if stat.Mask&linux.STATX_NLINK != 0 {
		i.inode.nlink.Store(stat.Nlink)
	}
	if stat.Mask&linux.STATX_SIZE != 0 {
		i.updateSizeLocked(stat.Size)
	}
}

// Precondition: fs.renameMu is locked if d is a socket.
func (i *directfsInode) chmod(ctx context.Context, mode uint16, d *dentry) error {
	if i.backendFile == nil {
		return unix.EIO
	}
	return i.backendFile.Chmod(uint32(mode))
}

// Preconditions:
//   - i.handleMu is locked if d is a regular file.
//   - fs.renameMu is locked if d is a symlink.
//
// Precondition: fs.renameMu is locked.
func (i *directfsInode) prepareSetStat(ctx context.Context, stat *linux.Statx, d *dentry) error {
	if i.backendFile != nil {
		return nil
	}
	if stat.Mask&unix.STATX_SIZE != 0 ||
		(stat.Mask&(unix.STATX_ATIME|unix.STATX_MTIME) != 0 && i.isRegularFile()) {
		// Need to ensure a writable FD is available. See setStatLocked() to
		// understand why.
		return d.ensureSharedHandle(ctx, false /* read */, true /* write */, false /* trunc */)
	}
	return nil
}

// Preconditions:
//   - i.handleMu is locked.
//   - fs.renameMu is locked.
func (i *directfsInode) setStatLocked(ctx context.Context, stat *linux.Statx, clearPrivs bool, d *dentry) (uint32, error) {
	if i.backendFile == nil {
		return stat.Mask, unix.EIO
	}
	return i.backendFile.SetStat(stat, clearPrivs)
}

// Precondition: i.handleMu must be locked.
func (i *directfsInode) destroy(ctx context.Context) {
	if i.backendFile != nil {
		i.backendFile.Close()
		i.backendFile = nil
		i.controlFD = -1
	} else if i.controlFD >= 0 {
		_ = unix.Close(i.controlFD)
		i.controlFD = -1
	}
}

func (i *directfsInode) getHostChild(name string) (*dentry, error) {
	if i.backendFile == nil {
		return nil, unix.EIO
	}
	file, err := i.backendFile.Lookup(name)
	if err != nil {
		return nil, err
	}
	return i.fs.newDirectfsDentryWithFile(file.FD(), file)
}

func (i *directfsInode) getXattr(ctx context.Context, name string, size uint64, d *dentry) (string, error) {
	if i.backendFile == nil {
		return "", unix.EIO
	}
	if name == linux.XATTR_SECURITY_CAPABILITY {
		size = 0 // Namespace fixup precedes the caller's final size check.
	}
	return i.backendFile.GetXattr(name, size)
}

func (i *directfsInode) setXattr(ctx context.Context, opts *vfs.SetXattrOptions, d *dentry) error {
	if i.backendFile == nil {
		return unix.EIO
	}
	return i.backendFile.SetXattr(opts.Name, opts.Value, opts.Flags)
}

func (i *directfsInode) listXattr(ctx context.Context, size uint64, d *dentry) ([]string, error) {
	if i.backendFile == nil {
		return nil, unix.EIO
	}
	return i.backendFile.ListXattr(0)
}

func (i *directfsInode) removeXattr(ctx context.Context, name string, d *dentry) error {
	if i.backendFile == nil {
		return unix.EIO
	}
	return i.backendFile.RemoveXattr(name)
}

// getCreatedChild opens the newly created child, sets its uid/gid, constructs
// a disconnected dentry and returns it.
func (i *directfsInode) mknod(ctx context.Context, name string, creds *auth.Credentials, opts *vfs.MknodOptions, d *dentry) (*dentry, error) {
	if _, ok := opts.Endpoint.(transport.HostBoundEndpoint); ok {
		return i.bindAt(ctx, name, creds, opts, d)
	}
	if i.backendFile == nil {
		return nil, unix.EIO
	}
	file, err := i.backendFile.Mknod(name, opts.Mode, creds.EffectiveKUID, creds.EffectiveKGID, opts.DevMinor, opts.DevMajor)
	if err != nil {
		return nil, err
	}
	return i.fs.newDirectfsDentryWithFile(file.FD(), file)
}

// Precondition: opts.Endpoint != nil and is transport.HostBoundEndpoint type.
func (i *directfsInode) bindAt(ctx context.Context, name string, creds *auth.Credentials, opts *vfs.MknodOptions, d *dentry) (*dentry, error) {
	sockType := opts.Endpoint.(transport.Endpoint).Type()
	file, bound, err := bindSocket(i.backendFile, i.fs.hostUDS, name, sockType, opts.Mode, creds.EffectiveKUID, creds.EffectiveKGID)
	if err != nil {
		return nil, err
	}
	hbep := opts.Endpoint.(transport.HostBoundEndpoint)
	if err := hbep.SetBoundSocketFD(ctx, bound); err != nil {
		cleanupErr := i.backendFile.UnlinkIfSame(name, file.id.dev, file.id.ino)
		file.Close()
		if cleanupErr != nil {
			log.Warningf("error unlinking socket %q after bind failure: %v", filepath.Join(genericDebugPathname(i.fs, d), name), cleanupErr)
		}
		return nil, err
	}
	child, err := i.fs.newDirectfsDentryWithFile(file.FD(), file)
	if err != nil {
		hbep.ResetBoundSocketFD(ctx)
		return nil, err
	}
	child.inode.endpoint = opts.Endpoint
	child.IncRef()
	return child, nil
}

// Precondition: i.fs.renameMu must be locked.
func (i *directfsInode) link(target *dentry, name string, d *dentry) (*dentry, error) {
	if i.backendFile == nil {
		return nil, unix.EIO
	}
	file, err := i.backendFile.Link(target.inode.impl.(*directfsInode).backendFile, name)
	if err != nil {
		return nil, err
	}
	return i.fs.newDirectfsDentryWithFile(file.FD(), file)
}

func (i *directfsInode) mkdir(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, createDentry bool, d *dentry) (*dentry, error) {
	if i.backendFile == nil {
		return nil, unix.EIO
	}
	file, err := i.backendFile.Mkdir(name, mode, uid, gid)
	if err != nil {
		return nil, err
	}
	if !createDentry {
		file.Close()
		return nil, nil
	}
	return i.fs.newDirectfsDentryWithFile(file.FD(), file)
}

func (i *directfsInode) symlink(name, target string, creds *auth.Credentials, d *dentry) (*dentry, error) {
	if i.backendFile == nil {
		return nil, unix.EIO
	}
	file, err := i.backendFile.Symlink(name, target, creds.EffectiveKUID, creds.EffectiveKGID)
	if err != nil {
		return nil, err
	}
	return i.fs.newDirectfsDentryWithFile(file.FD(), file)
}

func (i *directfsInode) openCreate(name string, accessFlags uint32, mode linux.FileMode, uid auth.KUID, gid auth.KGID, createDentry bool, d *dentry) (*dentry, handle, error) {
	if i.backendFile == nil {
		return nil, noHandle, unix.EIO
	}
	file, fd, err := i.backendFile.Create(name, accessFlags, mode, uid, gid)
	if err != nil {
		return nil, noHandle, err
	}
	if !createDentry {
		file.Close()
		return nil, handle{fd: int32(fd)}, nil
	}
	child, err := i.fs.newDirectfsDentryWithFile(file.FD(), file)
	if err != nil {
		_ = unix.Close(fd)
		return nil, noHandle, err
	}
	return child, handle{fd: int32(fd)}, nil
}

func (i *directfsInode) getDirentsLocked(recordDirent func(name string, key inoKey, dType uint8), d *dentry) error {
	if i.backendFile == nil {
		return unix.EIO
	}
	entries, err := i.backendFile.ReadDir()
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
func (i *directfsInode) connect(ctx context.Context, sockType linux.SockType, d *dentry) (int, error) {
	return connectSocket(i.backendFile, i.fs.hostUDS, sockType)
}

func (i *directfsInode) readlink() (string, error) {
	if i.backendFile == nil {
		return "", unix.EIO
	}
	return i.backendFile.Readlink()
}

func (i *directfsInode) statfs() (linux.Statfs, error) {
	var statFS unix.Statfs_t
	if err := unix.Fstatfs(i.controlFD, &statFS); err != nil {
		return linux.Statfs{}, err
	}
	return linux.Statfs{
		BlockSize:       statFS.Bsize,
		FragmentSize:    statFS.Bsize,
		Blocks:          statFS.Blocks,
		BlocksFree:      statFS.Bfree,
		BlocksAvailable: statFS.Bavail,
		Files:           statFS.Files,
		FilesFree:       statFS.Ffree,
		NameLength:      uint64(statFS.Namelen),
	}, nil
}

// doRevalidationDirectfs stats all dentries in `state`. It will update or
// invalidate dentries in the cache based on the result.
//
// Preconditions:
//   - fs.renameMu must be locked.
//   - InteropModeShared is in effect.
func doRevalidationDirectfs(ctx context.Context, vfsObj *vfs.VirtualFilesystem, state *revalidateState, ds **[]*dentry) error {
	// Explicitly declare start dentry, instead of using the function receiver.
	// The function receiver has to be named `d` (to be consistent with other
	// receivers). But `d` variable is also used below in various places. This
	// helps with readability and makes code less error prone.
	start := state.start.inode.impl.(*directfsInode)
	if state.refreshStart {
		if err := start.updateMetadata(ctx); err != nil {
			return err
		}
	}

	parent := start
	for _, d := range state.dentries {
		var stat unix.Statx_t
		// Lock metadata *before* getting attributes for d.
		d.inode.metadataMu.Lock()
		var err error
		if parent.backendFile != nil {
			var file BackendFile
			file, err = parent.backendFile.Lookup(d.name)
			if err == nil {
				err = file.Stat(file.FD(), &stat)
				file.Close()
			}
		} else {
			err = unix.Statx(parent.controlFD, d.name, unix.AT_SYMLINK_NOFOLLOW|unix.AT_NO_AUTOMOUNT, unix.STATX_BASIC_STATS|unix.STATX_BTIME, &stat)
		}
		if err != nil && err != unix.ENOENT {
			d.inode.metadataMu.Unlock()
			return err
		}
		found := err == nil

		// Note that synthetic dentries will always fail this comparison check.
		if !found ||
			d.inode.inoKey != inoKeyFromUnixStatx(&stat) ||
			uint32(stat.Mode)&unix.S_IFMT != d.inode.fileType() {
			d.inode.metadataMu.Unlock()
			if !found && d.inode.isSynthetic() {
				// We have a synthetic file, and no remote file has arisen to replace
				// it.
				return nil
			}
			// The file at this path has changed or no longer exists. Mark the
			// dentry invalidated.
			d.invalidate(ctx, vfsObj, ds)
			return nil
		}

		// The file at this path hasn't changed. Just update cached metadata.
		d.inode.impl.(*directfsInode).updateMetadataFromStatxLocked(&stat) // +checklocksforce: i.metadataMu is locked above.
		d.inode.metadataMu.Unlock()

		// Advance parent.
		parent = d.inode.impl.(*directfsInode)
	}
	return nil
}

func checkSupportedFileType(mode uint32) error {
	switch mode & unix.S_IFMT {
	case unix.S_IFREG, unix.S_IFDIR, unix.S_IFLNK, unix.S_IFCHR, unix.S_IFSOCK, unix.S_IFIFO:
		return nil

	default:
		return unix.EPERM
	}
}
