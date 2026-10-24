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
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fsutil"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// We do *not* define an interface for dentry.impl because making interface
// method calls is almost 2.5x slower than calling the same method on a
// concrete type. Instead, we use type assertions in switch statements. The
// asserted type is a concrete dentry implementation and methods are called
// directly on the concrete type. This helps in the following ways:
//
// 1. This is faster because concrete type assertion just needs to compare the
//    itab pointer in the interface value to a constant which is relatively
//    cheap. Benchmarking showed that such type switches don't add almost any
//    overhead.
// 2. Passing any pointer to an interface method immediately causes the pointed
//    object to escape to heap. Making concrete method calls allows escape
//    analysis to proceed as usual and avoids heap allocations.
//
// Also note that the default case in these type switch statements panics. We
// do not do panic(fmt.Sprintf("... %T", i.impl)) because somehow it adds a lot
// of overhead to the type switch. So instead we panic with a constant string.

// Precondition: i.handleMu must be locked.
func (i *inode) isReadHandleOk() bool {
	switch it := i.impl.(type) {
	case *directfsInode:
		return it.readFD.RacyLoad() >= 0
	case nil: // synthetic inode
		return false
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: i.handleMu must be locked.
func (i *inode) isWriteHandleOk() bool {
	switch i.impl.(type) {
	case *directfsInode:
		return i.writeFD.RacyLoad() >= 0
	case nil: // synthetic inode
		return false
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: i.handleMu must be locked.
func (i *inode) readHandle() handle {
	switch i.impl.(type) {
	case *directfsInode:
		return handle{fd: i.readFD.RacyLoad()}
	case nil: // synthetic dentry
		return noHandle
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: i.handleMu must be locked.
func (i *inode) writeHandle() handle {
	switch i.impl.(type) {
	case *directfsInode:
		return handle{fd: i.writeFD.RacyLoad()}
	case nil: // synthetic inode
		return noHandle
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - !d.isSynthetic().
//   - fs.renameMu is locked.
func (d *dentry) openHandle(ctx context.Context, read, write, trunc bool) (handle, error) {
	flags := uint32(unix.O_RDONLY)
	switch {
	case read && write:
		flags = unix.O_RDWR
	case read:
		flags = unix.O_RDONLY
	case write:
		flags = unix.O_WRONLY
	default:
		log.Debugf("openHandle called with read = write = false. Falling back to read only FD.")
	}
	if trunc {
		flags |= unix.O_TRUNC
	}
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.openHandle(ctx, flags, d)
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - i.handleMu must be locked.
//   - !d.isSynthetic().
func (i *inode) updateHandles(ctx context.Context, h handle, readable, writable bool) {
	switch i.impl.(type) {
	case *directfsInode:
		// No update needed.
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - i.handleMu must be locked.
//   - !d.isSynthetic().
func (i *inode) closeHostFDs() {
	// Close FDs, other than what is owned by i.mmapFile.
	// We can use RacyLoad() because i.handleMu is locked.
	realMmapFD := i.mmapFile.FD()
	readFD := int(i.readFD.RacyLoad())
	if readFD >= 0 && readFD != realMmapFD {
		_ = unix.Close(readFD)
	}
	if writeFD := int(i.writeFD.RacyLoad()); writeFD >= 0 && readFD != writeFD && writeFD != realMmapFD {
		_ = unix.Close(int(i.writeFD.RacyLoad()))
	}
	i.readFD = atomicbitops.FromInt32(-1)
	i.writeFD = atomicbitops.FromInt32(-1)
	i.mmapFD = atomicbitops.FromInt32(-1)

	i.mmapFile.MappableRelease() // eventually closes realMmapFD

	switch it := i.impl.(type) {
	case *directfsInode:
		if it.controlFD >= 0 {
			_ = unix.Close(it.controlFD)
			it.controlFD = -1
		}
	}
}

// updateMetadataLocked updates the dentry's metadata fields. The h parameter
// is optional. If it is not provided, an appropriate FD should be chosen to
// stat the remote file.
//
// Preconditions:
//   - !d.isSynthetic().
//   - i.metadataMu is locked.
//
// +checklocks:i.metadataMu
func (i *inode) updateMetadataLocked(ctx context.Context, h handle) error {
	// Need checklocksforce below because checklocks has no way of knowing that
	// i.impl.(*dentryImpl).dentry == d. It can't know that the right metadataMu
	// is already locked.
	switch it := i.impl.(type) {
	case *directfsInode:
		return it.updateMetadataLocked(h) // +checklocksforce: acquired by precondition.
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - !d.isSynthetic().
//   - fs.renameMu is locked.
func (d *dentry) prepareSetStat(ctx context.Context, stat *linux.Statx) error {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.prepareSetStat(ctx, stat, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: fs.renameMu is locked if d is a socket.
func (d *dentry) chmod(ctx context.Context, mode uint16) error {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.chmod(ctx, mode, d)
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - !d.isSynthetic().
//   - i.handleMu is locked.
//   - fs.renameMu is locked.
func (d *dentry) setStatLocked(ctx context.Context, stat *linux.Statx, clearPrivs bool) (uint32, error, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		failureMask, failureErr := it.setStatLocked(ctx, stat, clearPrivs, d)
		return failureMask, failureErr, nil
	default:
		panic("unknown inode implementation")
	}
}

func (i *inode) backendFile() BackendFile {
	if impl, ok := i.impl.(*directfsInode); ok {
		return impl.backendFile
	}
	return nil
}

// +checklocks:d.inode.metadataMu
func (d *dentry) refreshHostMetadataLocked(ctx context.Context) error {
	if d.inode.backendFile() != nil && !d.inode.cachedMetadataAuthoritative() {
		return d.inode.updateMetadataLocked(ctx, noHandle)
	}
	return nil
}

// dropHostCapability clears the shared inode attribute through its backend.
// The caller holds metadataMu when updating a regular file.
func (i *inode) dropHostCapability() error {
	if file := i.backendFile(); file != nil {
		if err := file.DropCapability(); err != nil {
			return err
		}
		i.xattrCache.addNegative(linux.XATTR_SECURITY_CAPABILITY)
	}
	return nil
}

// Precondition: i.handleMu must be locked.
func (i *inode) destroyImpl(ctx context.Context, d *dentry) {
	switch i := i.impl.(type) {
	case *directfsInode:
		i.destroy(ctx)
	case nil: // synthetic dentry
	default:
		panic("unknown inode implementation")
	}
}

// Postcondition: Caller must do dentry caching appropriately.
//
// +checklocksread:d.opMu
func (d *dentry) getRemoteChild(ctx context.Context, name string) (*dentry, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.getHostChild(name)
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - fs.renameMu must be locked.
//   - parent.opMu must be locked for reading.
//   - parent.isDir().
//   - !rp.Done() && rp.Component() is not "." or "..".
//
// Postcondition: The returned dentry is already cached appropriately.
//
// +checklocksread:d.opMu
func (i *inode) getRemoteChildAndWalkPathLocked(ctx context.Context, rp resolvingPath, ds **[]*dentry, d *dentry) (*dentry, error) {
	switch i.impl.(type) {
	case *directfsInode:
		// We need to check for races because opMu is read locked which allows
		// concurrent walks to occur.
		return i.fs.getRemoteChildLocked(ctx, d, rp.Component(), true /* checkForRace */, ds)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (d *dentry) listXattrImpl(ctx context.Context, size uint64) ([]string, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.listXattr(ctx, size, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (d *dentry) getXattrImpl(ctx context.Context, opts *vfs.GetXattrOptions) (string, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.getXattr(ctx, opts.Name, opts.Size, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (d *dentry) setXattrImpl(ctx context.Context, opts *vfs.SetXattrOptions) error {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.setXattr(ctx, opts, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (d *dentry) removeXattrImpl(ctx context.Context, name string) error {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.removeXattr(ctx, name, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (d *dentry) mknod(ctx context.Context, name string, creds *auth.Credentials, opts *vfs.MknodOptions) (*dentry, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.mknod(ctx, name, creds, opts, d)
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - !d.isSynthetic().
//   - !target.isSynthetic().
//   - i.fs.renameMu must be locked.
func (d *dentry) link(ctx context.Context, target *dentry, name string) (*dentry, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.link(target, name, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (d *dentry) mkdir(ctx context.Context, name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, createDentry bool) (*dentry, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.mkdir(name, mode, uid, gid, createDentry, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (d *dentry) symlink(ctx context.Context, name, target string, creds *auth.Credentials) (*dentry, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.symlink(name, target, creds, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (d *dentry) openCreate(ctx context.Context, name string, accessFlags uint32, mode linux.FileMode, uid auth.KUID, gid auth.KGID, createDentry bool) (*dentry, handle, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.openCreate(name, accessFlags, mode, uid, gid, createDentry, d)
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - d.isDir().
//   - i.handleMu must be locked.
//   - !d.isSynthetic().
func (d *dentry) getDirentsLocked(ctx context.Context, recordDirent func(name string, key inoKey, dType uint8)) error {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.getDirentsLocked(recordDirent, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (i *inode) flush(ctx context.Context) error {
	i.handleMu.RLock()
	defer i.handleMu.RUnlock()
	switch i.impl.(type) {
	case *directfsInode:
		// Nothing to do here.
		return nil
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (i *inode) allocate(ctx context.Context, mode, offset, length uint64) error {
	if err := i.dropHostCapability(); err != nil {
		return err
	}

	i.handleMu.RLock()
	defer i.handleMu.RUnlock()
	switch i.impl.(type) {
	case *directfsInode:
		return unix.Fallocate(int(i.writeFD.RacyLoad()), uint32(mode), int64(offset), int64(length))
	default:
		panic("unknown inode implementation")
	}
}

// Preconditions:
//   - !d.isSynthetic().
//   - fs.renameMu is locked.
func (d *dentry) connect(ctx context.Context, sockType linux.SockType) (int, error) {
	switch it := d.inode.impl.(type) {
	case *directfsInode:
		return it.connect(ctx, sockType, d)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (i *inode) readlinkImpl(ctx context.Context) (string, error) {
	switch it := i.impl.(type) {
	case *directfsInode:
		return it.readlink()
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (i *inode) unlink(ctx context.Context, name string, flags uint32) error {
	switch it := i.impl.(type) {
	case *directfsInode:
		if it.backendFile != nil {
			return it.backendFile.Unlink(name, flags)
		}
		return unix.Unlinkat(it.controlFD, name, int(flags))
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (i *inode) rename(ctx context.Context, oldName string, newParent *dentry, newName string, flags uint32) error {
	switch it := i.impl.(type) {
	case *directfsInode:
		if it.backendFile != nil {
			return it.backendFile.Rename(oldName, newParent.inode.impl.(*directfsInode).backendFile, newName, flags)
		}
		return fsutil.RenameAt2(it.controlFD, oldName, newParent.inode.impl.(*directfsInode).controlFD, newName, flags)
	default:
		panic("unknown inode implementation")
	}
}

// Precondition: !d.isSynthetic().
func (i *inode) statfs(ctx context.Context) (linux.Statfs, error) {
	switch it := i.impl.(type) {
	case *directfsInode:
		return it.statfs()
	default:
		panic("unknown inode implementation")
	}
}

// doRevalidation calls into r.start's dentry implementation to perform
// revalidation on all the dentries contained in r.
//
// Preconditions:
//   - fs.renameMu must be locked.
//   - InteropModeShared is in effect.
func (r *revalidateState) doRevalidation(ctx context.Context, vfsObj *vfs.VirtualFilesystem, ds **[]*dentry) error {
	// Skip synthetic dentries because there is no actual implementation that can
	// be used to walk the remote filesystem. A start dentry cannot be replaced.
	if r.start.inode.isSynthetic() {
		return nil
	}
	switch r.start.inode.impl.(type) {
	case *directfsInode:
		return doRevalidationDirectfs(ctx, vfsObj, r, ds)
	default:
		panic("unknown inode implementation")
	}
}
