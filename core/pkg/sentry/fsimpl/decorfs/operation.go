//go:build linux || android

package decorfs

import (
	"crypto/rand"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"path/filepath"
	"strings"
	"sync"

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

var errUnlocated = errors.New("decorfs: recovery requires an original inode reference")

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

// recordRef is one copy of a decision record. The same decision is stored in
// every bucket that must be able to discover it on its own.
type recordRef struct {
	bucket uint8
	slot   int
}

// pendingDecision is one decoded record with every copy that must be retired
// together with it.
type pendingDecision struct {
	record decisionRecord
	refs   []recordRef
}

// operation coordinates one namespace change. It owns no durable decision: the
// copies in the bucket tables are the only durable state, and recovery decides
// what to do by looking at the host namespace and the metadata slot.
type operation struct {
	ID       uint64
	Kind     int
	Source   operationName
	Target   operationName
	Object   string
	Original fileID
	Count    int64
	Created  fileID
	Mode     uint32
	Added    uint32
	Path     string

	records []recordRef
}

func newOperationID() (uint64, error) {
	var raw [8]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return 0, err
	}
	return binary.LittleEndian.Uint64(raw[:]), nil
}

// newObjectID names a converted inode's backing object. It is random rather than
// derived from dev/ino, so an inode number reused by the host cannot resurrect a
// previous object.
func newObjectID() (string, error) {
	var raw [16]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(raw[:]), nil
}

func (op *operation) staged() string {
	return ".decorfs-" + itoa16(op.ID)
}

func (op *operation) row() linkCount {
	return linkCount{object: op.Object, id: op.Original, count: op.Count}
}

// recordMode packs the only per-kind scalar a record needs: the file mode for a
// create and the added permission bits for a temporary DAC change.
func recordMode(op *operation) uint32 {
	if op.Kind == operationDAC {
		return op.Added
	}
	return op.Mode
}

func (op *operation) decision() decisionRecord {
	record := decisionRecord{
		kind:        uint8(op.Kind),
		mode:        recordMode(op),
		count:       uint32(op.Count),
		id:          op.ID,
		parent:      op.Target.Parent,
		source:      op.Source.Parent,
		sourceEntry: op.Source.Entry,
		original:    op.Original,
		created:     op.Created,
		path:        op.recordPath(),
		sourcePath:  op.Source.Path,
		name:        op.Target.Name,
		sourceName:  op.Source.Name,
	}
	copy(record.object[:], decodeObject(op.Object))
	return record
}

// recordPath is the locator stored in the record: a DAC decision names the inode
// it temporarily widened, everything else names the target entry's parent.
func (op *operation) recordPath() string {
	if op.Kind == operationDAC {
		return op.Path
	}
	return op.Target.Path
}

func (record decisionRecord) operation() *operation {
	result := &operation{
		ID:       record.id,
		Kind:     int(record.kind),
		Object:   hexObject(record.object),
		Original: record.original,
		Count:    int64(record.count),
		Created:  record.created,
		Source: operationName{
			Path:   record.sourcePath,
			Parent: record.source,
			Name:   record.sourceName,
			Entry:  record.sourceEntry,
		},
		Target: operationName{
			Path:   record.path,
			Parent: record.parent,
			Name:   record.name,
		},
	}
	if result.Kind == operationDAC {
		result.Added = record.mode
		result.Path = record.path
	} else {
		result.Mode = record.mode
	}
	return result
}

// lockScope lists the buckets an operation or its recovery touches.
func (op *operation) lockScope() []fileID {
	ids := op.participants()
	if op.Kind == operationCreate && op.Created.ino != 0 {
		ids = append(append([]fileID{}, ids...), op.Created)
	}
	return ids
}

// participants lists the buckets that must be able to discover this decision.
func (op *operation) participants() []fileID {
	switch op.Kind {
	case operationCreate:
		// The child bucket is not leased while the record is written, so the
		// decision lives only in the parent. Recovery derives the child from the
		// recorded identity.
		return []fileID{op.Target.Parent}
	case operationAdd, operationRemove:
		return []fileID{op.Target.Parent, op.Original}
	case operationConvert, operationRename:
		return []fileID{op.Source.Parent, op.Target.Parent, op.Original}
	case operationDAC:
		return []fileID{op.Original}
	}
	return nil
}

// start writes one copy per participant bucket. The caller holds every
// participant bucket exclusively.
func (op *operation) start(b *hostState, files ...*hostFile) error {
	if op.ID == 0 {
		id, err := newOperationID()
		if err != nil {
			return err
		}
		op.ID = id
	}
	if op.Kind == operationConvert && op.Object == "" {
		object, err := newObjectID()
		if err != nil {
			return err
		}
		op.Object = object
	}
	record := op.decision()
	seen := make(map[uint8]struct{}, 3)
	op.records = op.records[:0]
	for _, id := range op.participants() {
		bucket := id.bucket()
		if _, duplicate := seen[bucket]; duplicate {
			continue
		}
		seen[bucket] = struct{}{}
		slot, err := b.store.table(id).allocRecord(record)
		if err != nil {
			op.clearRecords(b)
			return err
		}
		op.records = append(op.records, recordRef{bucket: bucket, slot: slot})
	}
	b.step("prepared", op)
	return nil
}

// publish renames the staged node into place. The owner slot was written before
// this point, so the name never becomes visible with an unpublished owner.
func (op *operation) publish(b *hostState, parent *hostFile) error {
	staged, err := op.entry(parent, op.staged())
	if err != nil {
		return err
	}
	defer staged.Close()
	if staged.id != op.Created {
		return unix.ESTALE
	}
	return parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Renameat2(parent.FD(), op.staged(), parent.FD(), op.Target.Name, unix.RENAME_NOREPLACE)
	})
}

// persist republishes the decision after the staged identity is known. It runs
// while the parent bucket is leased, and only touches that bucket.
func (op *operation) persist(b *hostState) error {
	table := b.store.tables[op.Target.Parent.bucket()]
	slot, err := table.allocRecord(op.decision())
	if err != nil {
		return err
	}
	op.records = []recordRef{{bucket: op.Target.Parent.bucket(), slot: slot}}
	return table.clearRecordCopies(op.ID, slot)
}

// failLocked retires a decision whose participant buckets are already held.
func (op *operation) failLocked(b *hostState, files ...*hostFile) error {
	if err := op.recover(b, files...); err != nil {
		return err
	}
	return op.done(b)
}

// abandon retires a decision that could not complete. It runs with no bucket
// held and takes the participant set in order.
func (op *operation) abandon(b *hostState, files ...*hostFile) error {
	// Retiring writes the same tables recovery scans, so it needs the barrier
	// too: without it, its record/arena writes can interleave with a scan.
	b.lifetime.RLock()
	if b.closed {
		b.lifetime.RUnlock()
		return unix.EBADF
	}
	if err := b.namespace.lock(false); err != nil {
		b.lifetime.RUnlock()
		return err
	}
	defer func() {
		b.namespace.unlock(false)
		b.lifetime.RUnlock()
	}()
	indices := make([]uint8, 0, 3)
	for _, id := range op.lockScope() {
		indices = append(indices, id.bucket())
	}
	release, err := b.acquireBuckets(true, indices...)
	if err != nil {
		return err
	}
	defer release()
	return op.failLocked(b, files...)
}

// releaseOnce makes an unlock idempotent: a failure path releases early and the
// deferred call must not release twice.
func releaseOnce(release func()) func() {
	var once sync.Once
	return func() { once.Do(release) }
}

func (record decisionRecord) touches(ids []fileID) bool {
	for _, id := range ids {
		if id == record.parent || id == record.source || id == record.original || id == record.created || id == record.sourceEntry {
			return true
		}
	}
	return false
}

func (op *operation) clearRecords(b *hostState) {
	for _, ref := range op.records {
		_ = b.store.tables[ref.bucket].clearRecordByID(op.ID)
	}
	op.records = nil
}

// done retires the decision. The caller still holds the participant buckets.
func (op *operation) done(b *hostState) error {
	var failure error
	for _, ref := range op.records {
		failure = errors.Join(failure, b.store.tables[ref.bucket].clearRecordByID(op.ID))
	}
	op.records = nil
	return failure
}

func (op *operation) parent(b *hostState, n operationName, files ...*hostFile) (*hostFile, error) {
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

func (op *operation) entry(parent *hostFile, name string) (*hostFile, error) {
	var result *hostFile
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

// nameAt reports the identity behind name, treating a missing entry as absent.
func (op *operation) nameAt(parent *hostFile, name string) (fileID, bool, error) {
	entry, err := op.entry(parent, name)
	if err == unix.ENOENT {
		return fileID{}, false, nil
	}
	if err != nil {
		return fileID{}, false, err
	}
	id := entry.id
	entry.Close()
	return id, true, nil
}

func (op *operation) alias(parent *hostFile, name string, create bool) error {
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

func (op *operation) checkBody(b *hostState) error {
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

func (op *operation) cleanupBody(b *hostState) error {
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

// settleLink applies the recorded link count for this object. Every branch is a
// assignment, so replaying a record cannot double-count.
func (op *operation) settleLink(b *hostState, count int64) error {
	return b.store.changeLink(op.Original, op.row(), count)
}

func (op *operation) recover(b *hostState, files ...*hostFile) error {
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
		err = op.recoverAdd(b, target)
	case operationRemove:
		err = op.recoverRemove(b, target)
	case operationConvert:
		source, openErr := op.parent(b, op.Source, files...)
		if openErr != nil {
			return openErr
		}
		defer source.Close()
		err = op.recoverConvert(b, source, target)
	case operationRename:
		source, openErr := op.parent(b, op.Source, files...)
		if openErr != nil {
			return openErr
		}
		defer source.Close()
		err = op.recoverRename(b, source, target)
	}
	if err != nil {
		return err
	}
	b.step("recovered", op)
	return nil
}

func (op *operation) validate() error {
	switch op.Kind {
	case operationCreate:
		if !op.Target.valid() || op.Mode&unix.S_IFMT == 0 {
			return unix.EIO
		}
	case operationConvert, operationAdd, operationRemove, operationRename:
		if op.Original.ino == 0 || op.Count <= 0 || op.Count >= int64(^uint32(0)) || !op.Target.valid() {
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

func (op *operation) recoverDAC(b *hostState, files ...*hostFile) error {
	var original *hostFile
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
	return nil
}

// recoverCreate rolls back a create whose name was never published. A published
// name keeps the owner that was written before the rename, so there is nothing
// left to do. Rolling back clears the slot before unlinking the staged node: the
// inode number must not be reusable while we still write to its slot.
func (op *operation) recoverCreate(b *hostState, parent *hostFile) error {
	staged, err := op.entry(parent, op.staged())
	if err == unix.ENOENT {
		if op.Created.ino == 0 {
			return nil
		}
		id, exists, err := op.nameAt(parent, op.Target.Name)
		if err != nil {
			return err
		}
		if exists && id != op.Created {
			return unix.ESTALE
		}
		return nil
	}
	if err != nil {
		return err
	}
	defer staged.Close()
	if staged.fileType != op.Mode&unix.S_IFMT {
		return unix.ESTALE
	}
	if op.Created.ino != 0 {
		if err := b.store.table(op.Created).put(op.Created, metaSlot{}, nil, true); err != nil {
			return err
		}
	}
	flags := 0
	if staged.fileType == unix.S_IFDIR {
		flags = unix.AT_REMOVEDIR
	}
	return parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Unlinkat(parent.FD(), op.staged(), flags) })
}

// aliasState reports whether name is this object's simulated link. The entry is
// opened without following, so its identity is the symlink and not the body.
func (op *operation) aliasState(parent *hostFile, name string) (bool, error) {
	entry, err := op.entry(parent, name)
	if err == unix.ENOENT {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	defer entry.Close()
	if entry.fileType != unix.S_IFLNK {
		return false, unix.ESTALE
	}
	target, err := entry.readlinkFD(entry.FD())
	if err != nil {
		return false, err
	}
	if target != parent.fs.body(op.row()) {
		return false, unix.ESTALE
	}
	return true, nil
}

func (op *operation) recoverAdd(b *hostState, parent *hostFile) error {
	exists, err := op.aliasState(parent, op.Target.Name)
	if err != nil {
		return err
	}
	if exists {
		return op.settleLink(b, op.Count+1)
	}
	return op.settleLink(b, op.Count)
}

func (op *operation) recoverRemove(b *hostState, parent *hostFile) error {
	exists, err := op.aliasState(parent, op.Target.Name)
	if err != nil {
		return err
	}
	if exists {
		return op.settleLink(b, op.Count)
	}
	if op.Count == 1 {
		if err := op.settleLink(b, 0); err != nil {
			return err
		}
		return op.cleanupBody(b)
	}
	return op.settleLink(b, op.Count-1)
}

func (op *operation) recoverConvert(b *hostState, source, target *hostFile) error {
	body, err := b.openRecoveryPath(b.body(op.row()))
	if err == unix.ENOENT {
		// Nothing moved: the source name must still denote the original inode.
		id, exists, nameErr := op.nameAt(source, op.Source.Name)
		if nameErr != nil {
			return nameErr
		}
		if exists && id != op.Original {
			return unix.ESTALE
		}
		return nil
	}
	if err != nil {
		return err
	}
	defer body.Close()
	if body.id != op.Original {
		return unix.ESTALE
	}
	if err := op.alias(source, op.Source.Name, true); err != nil {
		return err
	}
	if err := op.alias(target, op.Target.Name, true); err != nil {
		return err
	}
	return op.settleLink(b, 2)
}

func (op *operation) recoverRename(b *hostState, source, target *hostFile) error {
	id, exists, err := op.nameAt(source, op.Source.Name)
	if err != nil {
		return err
	}
	if exists && id == op.Source.Entry {
		// The rename never happened; the replaced alias is still in place.
		return nil
	}
	moved, err := op.entry(target, op.Target.Name)
	if err != nil {
		return err
	}
	defer moved.Close()
	if moved.id != op.Source.Entry {
		return unix.ESTALE
	}
	if op.Count == 1 {
		if err := op.settleLink(b, 0); err != nil {
			return err
		}
		return op.cleanupBody(b)
	}
	return op.settleLink(b, op.Count-1)
}

func itoa16(value uint64) string {
	const digits = "0123456789abcdef"
	var buffer [16]byte
	for index := 15; index >= 0; index-- {
		buffer[index] = digits[value&0xf]
		value >>= 4
	}
	return string(buffer[:])
}
