//go:build linux || android

package filebackend

import (
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"errors"
	"path/filepath"
	"strings"

	"golang.org/x/sys/unix"
)

const (
	operationCreate = iota + 1
	operationConvert
	operationAdd
	operationRemove
	operationRename
	operationDAC
)

var errUnlocated = errors.New("filebackend: recovery requires an original inode reference")

// operationName describes a directory entry while its parent is coordinated.
// Paths are locators; the parent and entry identities are always verified.
type operationName struct {
	Path   string
	Parent fileID
	Name   string
	Entry  fileID
}

func (n operationName) valid() bool {
	return n.Parent.ino != 0 && filepath.IsAbs(n.Path) && n.Name != "" && n.Name != "." && n.Name != ".." && !strings.ContainsAny(n.Name, "/\x00")
}

// operation is a bounded recovery record, not a permanent namespace ledger.
// Native data writes are not replayed. A committed record only finishes work;
// an uncommitted record restores the prior logical namespace.
type operation struct {
	ID        string
	Kind      int
	Committed bool `json:"-"`
	Source    operationName
	Target    operationName
	Object    string
	Original  fileID
	Count     int64
	Created   fileID
	Mode      uint32
	Added     uint32
	Path      string
}

func (op *operation) row() linkCount {
	return linkCount{object: op.Object, id: op.Original, count: op.Count}
}

func (op *operation) validate() error {
	decoded, err := hex.DecodeString(op.ID)
	if err != nil || len(decoded) != 16 {
		return unix.EIO
	}
	switch op.Kind {
	case operationCreate:
		if !op.Target.valid() || op.Mode&unix.S_IFMT == 0 {
			return unix.EIO
		}

		if op.Object != "" {
			object, err := hex.DecodeString(op.Object)
			if err != nil || len(object) != 16 || op.Original.ino == 0 || op.Count <= 0 || op.Count >= int64(^uint32(0)) {
				return unix.EIO
			}
		}
	case operationConvert, operationAdd, operationRemove, operationRename:
		object, err := hex.DecodeString(op.Object)
		if err != nil || len(object) != 16 || op.Original.ino == 0 || op.Count <= 0 || op.Count >= int64(^uint32(0)) || !op.Target.valid() {
			return unix.EIO
		}
		if (op.Kind == operationConvert || op.Kind == operationRename) && (!op.Source.valid() || op.Source.Entry.ino == 0) {
			return unix.EIO
		}
	case operationDAC:
		if op.Original.ino == 0 || op.Added == 0 || op.Added&^uint32(0o700) != 0 || (op.Path != "" && !filepath.IsAbs(op.Path)) {
			return unix.EIO
		}
	default:
		return unix.EIO
	}
	return nil
}

func (op *operation) start(b *Backend, files ...*File) error {
	var random [16]byte
	if _, err := rand.Read(random[:]); err != nil {
		return err
	}
	op.ID = hex.EncodeToString(random[:])
	if op.Kind == operationConvert && op.Object == "" {
		if _, err := rand.Read(random[:]); err != nil {
			return err
		}
		op.Object = hex.EncodeToString(random[:])
	}
	if err := op.validate(); err != nil {
		return err
	}
	ids := make([]fileID, 0, len(files))
	for _, f := range files {
		ids = append(ids, f.id)
	}
	for _, id := range []fileID{op.Source.Parent, op.Target.Parent, op.Original, op.Created} {
		if id.ino != 0 {
			ids = append(ids, id)
		}
	}
	if err := b.store.startOperation(op, ids...); err != nil {
		return err
	}
	b.step("prepared", op)
	return nil
}

func (op *operation) commit(b *Backend, keep bool, action func(*sql.Conn) error) error {
	err := b.store.commitOperation(op, keep, action)
	if err != nil {
		current, found, checkErr := b.store.operation(op.ID)
		if checkErr != nil {
			return b.failure(err, checkErr)
		}
		if found && !current.Committed {
			return err
		}
		// The decision was committed even if its acknowledgement failed.
	}
	op.Committed = true
	b.step("committed", op)
	return nil
}

func (op *operation) finish(b *Backend) error {
	err := b.store.finishOperation(op.ID)
	if err != nil {
		_, found, checkErr := b.store.operation(op.ID)
		if checkErr != nil {
			return b.failure(err, checkErr)
		}
		if found {
			return err
		}
	}
	b.step("finished", op)
	return nil
}

func (op *operation) fail(b *Backend, cause error, files ...*File) error {
	current, found, err := b.store.operation(op.ID)
	if err != nil {
		return b.failure(cause, err)
	}
	if !found {
		return cause
	}
	return b.failure(cause, current.recover(b, files...))
}

func (op *operation) parent(b *Backend, n operationName, files ...*File) (*File, error) {
	for _, f := range files {
		if f.id == n.Parent {
			fd, err := unix.FcntlInt(uintptr(f.FD()), unix.F_DUPFD_CLOEXEC, 0)
			if err != nil {
				return nil, err
			}
			return b.newFile(fd, false)
		}
	}
	f, err := b.openRecoveryPath(n.Path)
	if err != nil {
		return nil, err
	}
	if f.id != n.Parent || f.fileType != unix.S_IFDIR {
		f.Close()
		return nil, unix.ESTALE
	}
	return f, nil
}

func (op *operation) entry(parent *File, name string) (*File, error) {
	var result *File
	err := parent.tryAccessLocked(unix.S_IXUSR, func() error {
		fd, err := unix.Openat(parent.FD(), name, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		if err != nil {
			return err
		}
		result, err = parent.fs.newFile(fd, false)
		return err
	})
	return result, err
}

func (op *operation) alias(parent *File, name string, create bool) error {
	entry, err := op.entry(parent, name)
	if err == nil {
		defer entry.Close()
		if entry.fileType != unix.S_IFLNK {
			return unix.ESTALE
		}
		target, err := entry.readlinkFD(entry.FD())
		if err != nil {
			return err
		}
		if target != parent.fs.body(op.row()) {
			return unix.ESTALE
		}
		if create {
			return nil
		}
		return parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Unlinkat(parent.FD(), name, 0) })
	}
	if err != unix.ENOENT {
		return err
	}
	if !create {
		return nil
	}
	if err := op.checkBody(parent.fs); err != nil {
		return err
	}
	return parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Symlinkat(parent.fs.body(op.row()), parent.FD(), name) })
}

func (op *operation) checkBody(b *Backend) error {
	body, err := b.openRecoveryPath(b.body(op.row()))
	if err != nil {
		return err
	}
	defer body.Close()
	if body.id != op.Original {
		return unix.ESTALE
	}
	return nil
}

func (op *operation) cleanupBody(b *Backend) error {
	if op.Count != 1 {
		return nil
	}
	if err := op.checkBody(b); err != nil {
		if err == unix.ENOENT {
			return nil
		}
		return err
	}
	err := unix.Unlink(b.body(op.row()))
	if err == unix.ENOENT {
		return nil
	}
	if err == nil {
		b.step("body-removed", op)
	}
	return err
}

func (op *operation) recover(b *Backend, files ...*File) error {
	if err := op.validate(); err != nil {
		return err
	}
	b.step("recovering", op)
	if op.Kind == operationDAC {
		return op.recoverDAC(b, files...)
	}
	target, err := op.parent(b, op.Target, files...)
	if err != nil {
		return err
	}
	defer target.Close()
	switch op.Kind {
	case operationCreate:
		err = op.recoverCreate(b, target)
	case operationAdd:
		if !op.Committed {
			err = op.alias(target, op.Target.Name, false)
		}
	case operationRemove:
		if op.Committed {
			err = op.cleanupBody(b)
		} else {
			err = op.alias(target, op.Target.Name, true)
		}
	case operationConvert, operationRename:
		source, openErr := op.parent(b, op.Source, files...)
		if openErr != nil {
			return openErr
		}
		defer source.Close()
		if op.Kind == operationConvert {
			if !op.Committed {
				err = op.recoverConvert(b, source, target)
			}
		} else if op.Committed {
			err = op.cleanupBody(b)
		} else {
			err = op.recoverRename(source, target)
		}
	}
	if err != nil {
		return err
	}
	b.step("recovered", op)
	return op.finish(b)
}

func (op *operation) recoverDAC(b *Backend, files ...*File) error {
	var original *File
	for _, f := range files {
		if f.id == op.Original {
			original = f
			break
		}
	}
	if original == nil {
		if op.Path == "" {
			return errUnlocated
		}
		f, err := b.openRecoveryPath(op.Path)
		if err != nil {
			if err == unix.ENOENT {
				return errUnlocated
			}
			return err
		}
		defer f.Close()
		if f.id != op.Original {
			return errUnlocated
		}
		original = f
	}
	var stat unix.Statx_t
	if err := original.rawStat(original.FD(), &stat); err != nil {
		return err
	}
	if uint32(stat.Mode)&op.Added != 0 {
		if err := original.chmodLocked(uint32(stat.Mode) & 0o7777 &^ op.Added); err != nil {
			return err
		}
	}
	b.step("mode-restored", op)
	return op.finish(b)
}

func (op *operation) recoverCreate(b *Backend, parent *File) error {
	staged := ".filebackend-" + op.ID
	file, err := op.entry(parent, staged)
	if !op.Committed {
		if err == unix.ENOENT {
			return nil
		}
		if err != nil {
			return err
		}
		defer file.Close()
		if file.fileType != op.Mode&unix.S_IFMT {
			return unix.ESTALE
		}
		flags := 0
		if file.fileType == unix.S_IFDIR {
			flags = unix.AT_REMOVEDIR
		}
		return parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Unlinkat(parent.FD(), staged, flags) })
	}
	if op.Created.ino == 0 {
		return unix.EIO
	}
	if err == unix.ENOENT {
		final, err := op.entry(parent, op.Target.Name)
		if err != nil {
			return err
		}
		defer final.Close()
		if final.id != op.Created {
			return unix.ESTALE
		}
		if op.Object != "" {
			return op.cleanupBody(b)
		}
		return nil
	}
	if err != nil {
		return err
	}
	defer file.Close()
	if file.id != op.Created {
		return unix.ESTALE
	}
	flags := uint(unix.RENAME_NOREPLACE)
	if op.Target.Entry.ino != 0 {
		previous, err := op.entry(parent, op.Target.Name)
		if err != nil {
			return err
		}
		id := previous.id
		previous.Close()
		if id != op.Target.Entry {
			return unix.ESTALE
		}
		flags = 0
	}
	err = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Renameat2(parent.FD(), staged, parent.FD(), op.Target.Name, flags) })
	if err == nil {
		b.step("published", op)
	}
	if err == nil && op.Object != "" {
		return op.cleanupBody(b)
	}
	return err
}

func (op *operation) recoverConvert(b *Backend, source, target *File) error {
	// Validate the original data before withdrawing any names. A damaged or
	// replaced anchor is evidence to preserve, not permission to remove names.
	bodyState := op.checkBody(b)
	if bodyState != nil && bodyState != unix.ENOENT {
		return bodyState
	}
	if bodyState == unix.ENOENT {
		entry, err := op.entry(source, op.Source.Name)
		if err != nil {
			return err
		}
		id := entry.id
		entry.Close()
		if id != op.Original {
			return unix.ESTALE
		}
	}
	if err := op.alias(target, op.Target.Name, false); err != nil {
		return err
	}
	entry, err := op.entry(source, op.Source.Name)
	if err == nil {
		alias := entry.fileType == unix.S_IFLNK && entry.id != op.Original
		id := entry.id
		entry.Close()
		if alias {
			if err := op.alias(source, op.Source.Name, false); err != nil {
				return err
			}
		} else if id != op.Original {
			return unix.ESTALE
		}
	} else if err != unix.ENOENT {
		return err
	}
	bodyErr := op.checkBody(b)
	if bodyErr == unix.ENOENT {
		restored, err := op.entry(source, op.Source.Name)
		if err != nil {
			return err
		}
		defer restored.Close()
		if restored.id != op.Original {
			return unix.ESTALE
		}
		return nil
	}
	if bodyErr != nil {
		return bodyErr
	}
	current, err := op.entry(source, op.Source.Name)
	if err == nil {
		defer current.Close()
		if current.id != op.Original {
			return unix.ESTALE
		}
		return unix.Unlink(b.body(op.row()))
	}
	if err != unix.ENOENT {
		return err
	}
	return source.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Renameat2(unix.AT_FDCWD, b.body(op.row()), source.FD(), op.Source.Name, unix.RENAME_NOREPLACE)
	})
}

func (op *operation) recoverRename(source, target *File) error {
	original, err := op.entry(source, op.Source.Name)
	if err == nil {
		id := original.id
		original.Close()
		if id != op.Source.Entry {
			return unix.ESTALE
		}
		return op.alias(target, op.Target.Name, true)
	}
	if err != unix.ENOENT {
		return err
	}
	moved, err := op.entry(target, op.Target.Name)
	if err != nil {
		return err
	}
	id := moved.id
	moved.Close()
	if id != op.Source.Entry {
		return unix.ESTALE
	}
	err = source.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return target.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Renameat2(target.FD(), op.Target.Name, source.FD(), op.Source.Name, unix.RENAME_NOREPLACE)
		})
	})
	if err != nil {
		return err
	}
	return op.alias(target, op.Target.Name, true)
}
