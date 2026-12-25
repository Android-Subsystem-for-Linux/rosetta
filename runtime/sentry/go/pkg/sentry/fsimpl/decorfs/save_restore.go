//go:build linux || android

// Copyright 2020 The gVisor Authors.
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
	goContext "context"
	"fmt"

	hostdecorfs "github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/atomicbitops"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fdnotifier"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/refs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// Host FDs are not saved: after loading, each filesystem resolves its mount source and
// reopens saved dentries by name below it. Host files must therefore keep
// their names and types between save and restore. Virtual ownership and xattrs
// stay in the shared metadata store keyed by the reopened inode.

var _ vfs.FilesystemImplSaveRestoreExtension = (*filesystem)(nil)

type restoreKey struct{}

type restoreSource struct {
	dataDir  string
	restored **FilesystemType
}

// WithRestore makes the FilesystemType loaded under ctx open the host state of
// dataDir: the shared metadata store and l2s lock directories are process
// resources and are not part of a checkpoint.
func WithRestore(ctx context.Context, dataDir string, restored **FilesystemType) context.Context {
	return context.WithValue(ctx, restoreKey{}, restoreSource{dataDir: dataDir, restored: restored})
}

func (ft *FilesystemType) afterLoad(ctx goContext.Context) {
	source, ok := ctx.Value(restoreKey{}).(restoreSource)
	if !ok {
		panic("decorfs: restore context has no host state source")
	}
	host, err := hostdecorfs.OpenHost(source.dataDir)
	if err != nil {
		panic(fmt.Sprintf("decorfs: open host state in %q: %v", source.dataDir, err))
	}
	ft.host = host
	*source.restored = ft
}

// +stateify savable
type savedDentryRW struct {
	read  bool
	write bool
}

// PrepareSave implements vfs.FilesystemImplSaveRestoreExtension.PrepareSave.
func (fs *filesystem) PrepareSave(ctx context.Context, _ vfs.PrepareSaveOptions) error {
	// Purge cached dentries, which may not be reopenable after restore due to
	// permission changes.
	fs.renameMu.Lock()
	fs.evictAllCachedDentriesLocked(ctx, false /* keepRenameMu */)
	fs.renameMu.Unlock()
	fs.savedDentryRW = make(map[*dentry]savedDentryRW)

	fs.syncMu.Lock()
	for sffd := range fs.specialFileFDs {
		if sffd.dentry().inode.fileType() == linux.S_IFIFO && sffd.vfsfd.IsReadable() {
			if err := sffd.savePipeData(); err != nil {
				fs.syncMu.Unlock()
				return err
			}
		}
	}
	// Save file data for deleted regular files which are still accessible via
	// open application FDs.
	for d := fs.syncableDentries.head; d != nil; d = d.syncNext {
		if d.vfsd.IsDead() {
			if err := d.prepareSaveDead(ctx); err != nil {
				fs.syncMu.Unlock()
				return err
			}
		}
	}
	fs.syncMu.Unlock()

	// Flush host files.
	if err := fs.Sync(ctx); err != nil {
		return err
	}
	return fs.root.prepareSaveRecursive(ctx)
}

// Preconditions:
//   - fd represents a pipe.
//   - fd is readable.
func (fd *specialFileFD) savePipeData() error {
	fd.bufMu.Lock()
	defer fd.bufMu.Unlock()
	var buf [hostarch.MinPageSize]byte
	for {
		n, err := unix.Read(int(fd.hostFD), buf[:])
		if n > 0 {
			fd.buf = append(fd.buf, buf[:n]...)
		}
		if err == unix.EINTR {
			continue
		}
		if err != nil {
			if linuxerr.Equals(linuxerr.EAGAIN, err) {
				break
			}
			return err
		}
		if n == 0 {
			break
		}
	}
	if len(fd.buf) != 0 {
		fd.haveBuf.Store(1)
	}
	return nil
}

func (d *dentry) prepareSaveDead(ctx context.Context) error {
	if !d.inode.isRegularFile() && !d.isDir() {
		return fmt.Errorf("decorfs.dentry(%q).prepareSaveDead: only deleted dentries for regular files and directories can be saved, got %s", genericDebugPathname(d.inode.fs, d), linux.FileMode(d.inode.mode.Load()))
	}
	if !d.isDeleted() {
		return fmt.Errorf("decorfs.dentry(%q).prepareSaveDead: invalidated dentries can't be saved", genericDebugPathname(d.inode.fs, d))
	}
	if d.inode.isRegularFile() {
		// Get updated metadata for d in case we need to perform metadata
		// validation during restore.
		if err := d.inode.updateMetadata(ctx); err != nil {
			return err
		}
		if err := d.prepareSaveDeletedRegularFile(); err != nil {
			return err
		}
	}
	d.saveHandleRW()
	if d.inode.fs.savedDeletedOpenDentries == nil {
		d.inode.fs.savedDeletedOpenDentries = make(map[*dentry]struct{})
	}
	d.inode.fs.savedDeletedOpenDentries[d] = struct{}{}
	return nil
}

func (d *dentry) saveHandleRW() {
	if d.inode.isReadHandleOk() || d.inode.isWriteHandleOk() {
		d.inode.fs.savedDentryRW[d] = savedDentryRW{
			read:  d.inode.isReadHandleOk(),
			write: d.inode.isWriteHandleOk(),
		}
	}
}

// Preconditions:
//   - d.inode.isRegularFile()
//   - d.isDeleted()
func (d *dentry) prepareSaveDeletedRegularFile() error {
	d.inode.handleMu.RLock()
	defer d.inode.handleMu.RUnlock()
	fd := int(d.inode.readFD.RacyLoad())
	if fd < 0 {
		if d.inode.file == nil {
			return fmt.Errorf("deleted file %q has no host file", genericDebugPathname(d.inode.fs, d))
		}
		opened, err := d.inode.file.Open(unix.O_RDONLY)
		if err != nil {
			return fmt.Errorf("failed to open read handle for deleted file %q: %w", genericDebugPathname(d.inode.fs, d), err)
		}
		defer func() { _ = unix.Close(opened) }()
		fd = opened
	}
	d.inode.savedDeletedData = make([]byte, d.inode.size.Load())
	for done := 0; done < len(d.inode.savedDeletedData); {
		n, err := unix.Pread(fd, d.inode.savedDeletedData[done:], int64(done))
		if n > 0 {
			done += n
		}
		if err == unix.EINTR {
			continue
		}
		if err != nil {
			return fmt.Errorf("failed to read deleted file %q: %w", genericDebugPathname(d.inode.fs, d), err)
		}
		if n == 0 {
			return fmt.Errorf("failed to read all of deleted file %q: read %d bytes, expected %d", genericDebugPathname(d.inode.fs, d), done, len(d.inode.savedDeletedData))
		}
	}
	return nil
}

func (d *dentry) prepareSaveRecursive(ctx context.Context) error {
	if d.inode.isRegularFile() {
		// Get updated metadata for d in case we need to perform metadata
		// validation during restore.
		if err := d.inode.updateMetadata(ctx); err != nil {
			return err
		}
	}
	d.saveHandleRW()
	d.childrenMu.Lock()
	defer d.childrenMu.Unlock()
	for name, child := range d.children {
		if child == nil {
			delete(d.children, name)
			d.negChildren--
			continue
		}
		if err := child.prepareSaveRecursive(ctx); err != nil {
			return err
		}
	}
	return nil
}

// beforeSave is invoked by stateify.
func (d *dentry) beforeSave() {
	if d.vfsd.IsDead() {
		if _, ok := d.inode.fs.savedDeletedOpenDentries[d]; !ok {
			panic(fmt.Sprintf("decorfs.dentry(%q).beforeSave: dead dentry is not saved in fs.savedDeletedOpenDentries (deleted=%t, synthetic=%t)", genericDebugPathname(d.inode.fs, d), d.isDeleted(), d.inode.isSynthetic()))
		}
	}
}

// BeforeResume implements vfs.FilesystemImplSaveRestoreExtension.BeforeResume.
func (fs *filesystem) BeforeResume(_ context.Context) {
	for d := range fs.savedDeletedOpenDentries {
		d.inode.savedDeletedData = nil
	}
	fs.savedDeletedOpenDentries = nil
	fs.savedDentryRW = nil
}

// afterLoad is invoked by stateify.
func (i *inode) afterLoad(goContext.Context) {
	i.readFD = atomicbitops.FromInt32(-1)
	i.writeFD = atomicbitops.FromInt32(-1)
}

// afterLoad is invoked by stateify.
func (d *dentry) afterLoad(goContext.Context) {
	if d.refs.Load() != -1 {
		refs.Register(d)
	}
}

// afterLoad is invoked by stateify.
func (fd *specialFileFD) afterLoad(goContext.Context) {
	fd.hostFD = -1
}

// saveParent is called by stateify.
func (d *dentry) saveParent() *dentry {
	return d.parent.Load()
}

// loadParent is called by stateify.
func (d *dentry) loadParent(_ goContext.Context, parent *dentry) {
	d.parent.Store(parent)
}

// CompleteRestore implements
// vfs.FilesystemImplSaveRestoreExtension.CompleteRestore.
func (fs *filesystem) CompleteRestore(ctx context.Context, opts vfs.CompleteRestoreOptions) error {
	fs.inoByKey = make(map[inoKey]uint64)
	fs.inodeByKey = make(map[inoKey]*inode)
	ft := fs.vfsfs.FilesystemType().(*FilesystemType)
	root, err := ft.host.Resolve(fs.source, fs.readonly)
	if err != nil {
		return vfs.PrependErrMsg(fmt.Sprintf("failed to resolve mount source %q", fs.source), err)
	}
	if err := fs.root.inode.restoreFile(ctx, root, &opts, fs.root); err != nil {
		return vfs.PrependErrMsg("failed to restore root", err)
	}

	// Restore remaining dentries.
	if err := fs.root.restoreDescendantsRecursive(ctx, &opts); err != nil {
		return err
	}

	// Restore deleted files which are still accessible via open application FDs.
	filesToDelete := make(map[*dentry]string)
	dirsToDelete := make(map[*dentry]string)
	for d := range fs.savedDeletedOpenDentries {
		if err := d.restoreDeleted(ctx, &opts, filesToDelete, dirsToDelete); err != nil {
			return err
		}
	}

	// Re-open handles for specialFileFDs. Unlike the initial open
	// (dentry.openSpecialFile()), pipes are always opened without blocking;
	// non-readable pipe FDs are opened last to ensure that they don't get
	// ENXIO if another specialFileFD represents the read end of the same pipe.
	haveWriteOnlyPipes := false
	for fd := range fs.specialFileFDs {
		if fd.dentry().inode.fileType() == linux.S_IFIFO && !fd.vfsfd.IsReadable() {
			haveWriteOnlyPipes = true
			continue
		}
		if err := fd.completeRestore(); err != nil {
			return err
		}
	}
	if haveWriteOnlyPipes {
		for fd := range fs.specialFileFDs {
			if fd.dentry().inode.fileType() == linux.S_IFIFO && !fd.vfsfd.IsReadable() {
				if err := fd.completeRestore(); err != nil {
					return err
				}
			}
		}
	}

	for leafD, name := range filesToDelete {
		if err := leafD.parent.Load().inode.file.Unlink(name, 0 /* flags */); err != nil {
			return fmt.Errorf("failed to clean up recreated deleted file %q: %w", genericDebugPathname(fs, leafD), err)
		}
	}
	for len(dirsToDelete) > 0 {
		// In case of nested deleted directories, only leaf directories can be
		// deleted. Then repeat as parent directories become leaves.
		leafDirectories := make(map[*dentry]struct{})
		for d := range dirsToDelete {
			leafDirectories[d] = struct{}{}
		}
		for d := range dirsToDelete {
			delete(leafDirectories, d.parent.Load())
		}
		for leafD := range leafDirectories {
			// The name in dirsToDelete is the one used to create the temporary
			// directory, which may differ from leafD.name.
			if err := leafD.parent.Load().inode.file.Unlink(dirsToDelete[leafD], linux.AT_REMOVEDIR); err != nil {
				return fmt.Errorf("failed to clean up recreated deleted directory %q: %w", genericDebugPathname(fs, leafD), err)
			}
			delete(dirsToDelete, leafD)
		}
	}

	// Discard state only required during restore.
	fs.savedDeletedOpenDentries = nil
	fs.savedDentryRW = nil
	return nil
}

// Preconditions: d is not synthetic.
func (d *dentry) restoreDescendantsRecursive(ctx context.Context, opts *vfs.CompleteRestoreOptions) error {
	d.childrenMu.Lock()
	defer d.childrenMu.Unlock()
	for _, child := range d.children {
		if child == nil || child.inode.isSynthetic() {
			continue
		}
		if err := child.restoreFile(ctx, opts); err != nil {
			return err
		}
		if err := child.restoreDescendantsRecursive(ctx, opts); err != nil {
			return err
		}
	}
	return nil
}

// restoreFile reopens d by name below its restored parent.
func (d *dentry) restoreFile(ctx context.Context, opts *vfs.CompleteRestoreOptions) error {
	i := d.inode
	// With inode sharing, another dentry may already have restored the inode.
	if i.file != nil {
		return nil
	}
	parent := d.parent.Load().inode.file
	file, err := parent.Lookup(d.name)
	if err != nil {
		if !d.isDir() || !d.forMountpoint {
			return fmt.Errorf("failed to walk %q of type %#o in mount %q: %w", genericDebugPathname(i.fs, d), linux.FileMode(i.fileType()), i.fs.source, err)
		}
		// Recreate directories that were created for mount points, since a
		// restore does not mount again.
		if file, err = parent.Mkdir(d.name, i.mode.Load(), i.uid.Load(), i.gid.Load()); err != nil {
			return fmt.Errorf("failed to create mountpoint directory at %q in mount %q: %w", genericDebugPathname(i.fs, d), i.fs.source, err)
		}
	}
	return i.restoreFile(ctx, file, opts, d)
}

// restoreFile takes ownership of file.
func (i *inode) restoreFile(ctx context.Context, file *hostdecorfs.HostFile, opts *vfs.CompleteRestoreOptions, d *dentry) error {
	var stat unix.Statx_t
	hasXattrs, epoch, err := file.StatWithHint(file.FD(), &stat)
	if err != nil {
		file.Close()
		return fmt.Errorf("failed to stat %q in mount %q: %w", genericDebugPathname(i.fs, d), i.fs.source, err)
	}
	if got, want := uint32(stat.Mode)&linux.S_IFMT, i.fileType(); got != want {
		file.Close()
		return vfs.ErrCorruption{Err: fmt.Errorf("decorfs.dentry(%q in mount %q).restoreFile: file type changed from %#o to %#o", genericDebugPathname(i.fs, d), i.fs.source, want, got)}
	}
	i.file = file
	// inoKey is not preserved across checkpoint/restore: the host files may
	// have been recreated, so associate the new inoKey with the existing ino.
	i.inoKey = inoKeyFromUnixStatx(&stat)
	i.fs.inoMu.Lock()
	i.fs.inoByKey[i.inoKey] = i.ino
	i.fs.inoMu.Unlock()
	// inodeByKey contains non-directory inodes only.
	if !d.isDir() {
		i.fs.inodeMu.Lock()
		i.fs.inodeByKey[i.inoKey] = i
		i.fs.inodeMu.Unlock()
	}

	// Check metadata stability before updating metadata.
	i.metadataMu.Lock()
	defer i.metadataMu.Unlock()
	if i.isRegularFile() {
		if opts.ValidateFileSizes {
			if i.size.RacyLoad() != stat.Size {
				return vfs.ErrCorruption{Err: fmt.Errorf("decorfs.dentry(%q in mount %q).restoreFile: file size validation failed: size changed from %d to %d", genericDebugPathname(i.fs, d), i.fs.source, i.size.Load(), stat.Size)}
			}
		}
		if opts.ValidateFileModificationTimestamps {
			if want := dentryTimestamp(stat.Mtime); i.mtime.RacyLoad() != want {
				return vfs.ErrCorruption{Err: fmt.Errorf("decorfs.dentry(%q in mount %q).restoreFile: mtime validation failed: mtime changed from %+v to %+v", genericDebugPathname(i.fs, d), i.fs.source, linux.NsecToStatxTimestamp(i.mtime.RacyLoad()), linux.NsecToStatxTimestamp(want))}
			}
		}
	}
	i.updateMetadataFromStatxLocked(&stat)
	i.attrEpoch.Store(epoch)
	i.xattrsLoaded = !hasXattrs
	i.xattrs = nil

	if rw, ok := i.fs.savedDentryRW[d]; ok {
		if err := d.ensureSharedHandle(ctx, rw.read, rw.write, false /* trunc */, -1); err != nil {
			return fmt.Errorf("failed to restore file handles (read=%t, write=%t) for %q in mount %q: %w", rw.read, rw.write, genericDebugPathname(i.fs, d), i.fs.source, err)
		}
	}
	return nil
}

func (fd *specialFileFD) completeRestore() error {
	d := fd.dentry()
	hostFD, err := d.openHandle(fd.vfsfd.IsReadable(), fd.vfsfd.IsWritable(), false /* trunc */)
	if err != nil {
		return fmt.Errorf("failed to open handle for specialFileFD for %q: %w", genericDebugPathname(d.inode.fs, d), err)
	}
	if err := fdnotifier.AddFD(hostFD, &fd.queue); err != nil {
		_ = unix.Close(int(hostFD))
		return fmt.Errorf("failed to register restored stream for %q: %w", genericDebugPathname(d.inode.fs, d), err)
	}
	fd.hostFD = hostFD
	return nil
}
