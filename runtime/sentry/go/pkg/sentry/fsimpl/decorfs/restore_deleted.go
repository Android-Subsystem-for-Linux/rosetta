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
	"encoding/hex"
	"fmt"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/cleanup"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/rand"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// restoreDeleted restores a deleted dentry for a directory or regular file.
//
// Preconditions:
//   - d.isRegularFile() || d.isDir()
//   - d.savedDeletedData != nil iff d.isRegularFile()
func (d *dentry) restoreDeleted(ctx context.Context, opts *vfs.CompleteRestoreOptions, filesToDelete, dirsToDelete map[*dentry]string) error {
	parent := d.parent.Load()
	if _, ok := d.inode.fs.savedDeletedOpenDentries[parent]; ok {
		// Recursively restore the parent first if the parent is also deleted.
		if err := parent.restoreDeleted(ctx, opts, filesToDelete, dirsToDelete); err != nil {
			return err
		}
	}
	switch {
	case d.inode.isRegularFile():
		return d.restoreDeletedRegularFile(ctx, opts, filesToDelete)
	case d.isDir():
		return d.restoreDeletedDirectory(ctx, opts, dirsToDelete)
	default:
		return fmt.Errorf("decorfs.dentry(%q).restoreDeleted: invalid file type %s", genericDebugPathname(d.inode.fs, d), linux.FileMode(d.inode.mode.Load()))
	}
}

// createForRestore runs create under d.name or, if a new file already took
// d.name, under a random name. The caller keeps the temporary name for the rest
// of the restore step and then calls the returned function to restore d.name.
func (d *dentry) createForRestore(kind string, create func() error) (func(), error) {
	origName := d.name
	restoreName := func() { d.name = origName }
	err := create()
	if !linuxerr.Equals(linuxerr.EEXIST, err) {
		return restoreName, err
	}
	var suffix [8]byte
	if _, err := rand.Read(suffix[:]); err != nil {
		return restoreName, err
	}
	d.name = fmt.Sprintf("%s.tmp-gvisor-restore-%s", origName, hex.EncodeToString(suffix[:]))
	log.Warningf("Deleted %s %q was replaced with a new %s at the same path, using new name %q", kind, genericDebugPathname(d.inode.fs, d), kind, d.name)
	return restoreName, create()
}

func (d *dentry) restoreDeletedDirectory(ctx context.Context, opts *vfs.CompleteRestoreOptions, dirsToDelete map[*dentry]string) error {
	// Recreate the directory on the host filesystem. This will be deleted later.
	parent := d.parent.Load()
	restoreName, err := d.createForRestore("directory", func() error {
		file, err := parent.inode.file.Mkdir(d.name, d.inode.mode.Load(), d.inode.uid.Load(), d.inode.gid.Load())
		if err != nil {
			return err
		}
		file.Close()
		return nil
	})
	defer restoreName()
	if err != nil {
		return fmt.Errorf("failed to re-create deleted directory %q: %w", genericDebugPathname(d.inode.fs, d), err)
	}
	// Restore the directory.
	if err := d.restoreFile(ctx, opts); err != nil {
		if err := parent.inode.file.Unlink(d.name, linux.AT_REMOVEDIR); err != nil {
			log.Warningf("failed to clean up recreated deleted directory %q: %v", genericDebugPathname(d.inode.fs, d), err)
		}
		return fmt.Errorf("failed to restore deleted directory: %w", err)
	}
	// We will delete the directory later. We need to keep it around in case any
	// of its children need to be restored after this.
	dirsToDelete[d] = d.name
	delete(d.inode.fs.savedDeletedOpenDentries, d)
	return nil
}

func (d *dentry) restoreDeletedRegularFile(ctx context.Context, opts *vfs.CompleteRestoreOptions, filesToDelete map[*dentry]string) error {
	// Recreate the file on the host filesystem (this is temporary).
	parent := d.parent.Load()
	fd := -1
	restoreName, err := d.createForRestore("file", func() error {
		file, openedFD, err := parent.inode.file.Create(d.name, linux.O_WRONLY, d.inode.mode.Load(), d.inode.uid.Load(), d.inode.gid.Load())
		if err != nil {
			return err
		}
		file.Close()
		fd = openedFD
		return nil
	})
	defer restoreName()
	if err != nil {
		return fmt.Errorf("failed to re-create deleted file %q: %w", genericDebugPathname(d.inode.fs, d), err)
	}
	defer func() { _ = unix.Close(fd) }()
	// In case of errors, clean up the recreated file.
	unlinkCU := cleanup.Make(func() {
		if err := parent.inode.file.Unlink(d.name, 0 /* flags */); err != nil {
			log.Warningf("failed to clean up recreated deleted file %q: %v", genericDebugPathname(d.inode.fs, d), err)
		}
	})
	defer unlinkCU.Clean()
	// Write the file data to the recreated file.
	for done := 0; done < len(d.inode.savedDeletedData); {
		n, err := unix.Pwrite(fd, d.inode.savedDeletedData[done:], int64(done))
		if n > 0 {
			done += n
		}
		if err == unix.EINTR {
			continue
		}
		if err != nil {
			return fmt.Errorf("failed to write deleted file %q: %w", genericDebugPathname(d.inode.fs, d), err)
		}
		if n == 0 {
			return fmt.Errorf("failed to write all of deleted file %q: wrote %d bytes, expected %d", genericDebugPathname(d.inode.fs, d), done, len(d.inode.savedDeletedData))
		}
	}
	d.inode.savedDeletedData = nil
	// Restore the file. Note that timestamps may not match since we re-created
	// the file on the host.
	recreateOpts := *opts
	recreateOpts.ValidateFileModificationTimestamps = false
	if err := d.restoreFile(ctx, &recreateOpts); err != nil {
		return fmt.Errorf("failed to restore deleted regular file: %w", err)
	}
	// We will delete the file later.
	unlinkCU.Release()
	filesToDelete[d] = d.name
	delete(d.inode.fs.savedDeletedOpenDentries, d)
	return nil
}
