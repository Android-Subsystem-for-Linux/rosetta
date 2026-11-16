//go:build linux || android

package decorfs

import (
	"encoding/binary"
	"encoding/hex"
	"errors"
	"path/filepath"
	"strconv"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

type fileID struct{ dev, ino uint64 }

// bucket is FNV-1a64 over little-endian dev followed by little-endian ino.
// The low byte is the index and the three-digit directory name, 000..255.
func (id fileID) bucket() uint8 {
	hash := uint64(14695981039346656037)
	for _, value := range [...]uint64{id.dev, id.ino} {
		for shift := uint(0); shift < 64; shift += 8 {
			hash ^= uint64(byte(value >> shift))
			hash *= 1099511628211
		}
	}
	return uint8(hash)
}

type ownership struct {
	uid, gid       uint32
	hasUID, hasGID bool
}

type linkCount struct {
	object string
	id     fileID
	count  int64
}

type attribute struct{ name, value string }

// store owns the shared state of one data directory: the coordination page and
// one metadata table per bucket. It holds no locks itself; every method has a
// documented lease requirement and the caller already holds it.
type store struct {
	state  *stateFile
	root   string
	tables [bucketCount]*bucketTable
}

func openStore(privateRoot string) (*store, error) {
	state, err := openStateFile(filepath.Join(privateRoot, "state"))
	if err != nil {
		return nil, err
	}
	s := &store{state: state, root: privateRoot}
	for index := range s.tables {
		dir := filepath.Join(privateRoot, bucketName(uint8(index)))
		s.tables[index] = newBucketTable(dir, uint8(index), state)
	}
	return s, nil
}

func bucketName(bucket uint8) string {
	name := strconv.Itoa(int(bucket))
	for len(name) < 3 {
		name = "0" + name
	}
	return name
}

func (s *store) close() error {
	var failure error
	for _, table := range s.tables {
		if table != nil {
			failure = errors.Join(failure, table.close())
		}
	}
	if s.state != nil {
		if s.state.page != nil {
			failure = errors.Join(failure, unix.Msync(s.state.page, unix.MS_SYNC))
		}
		failure = errors.Join(failure, s.state.close())
	}
	return failure
}

func (s *store) table(id fileID) *bucketTable { return s.tables[id.bucket()] }

func (s *store) pending(bucket uint8) uint16 { return s.state.pending(bucket) }

func (s *store) attributes(id fileID) (ownership, linkCount, bool, error) {
	row := linkCount{id: id}
	slot, found, err := s.table(id).slot(id)
	if err != nil {
		return ownership{}, row, false, err
	}
	if !found {
		return ownership{}, row, false, nil
	}
	owner := ownership{uid: slot.uid, gid: slot.gid, hasUID: slot.has(metaFlagUID), hasGID: slot.has(metaFlagGID)}
	if slot.links != 0 {
		row.count = int64(slot.links)
		row.object = hex.EncodeToString(slot.object[:])
		if row.count <= 0 || row.count >= int64(^uint32(0)) {
			return ownership{}, linkCount{}, false, unix.EIO
		}
	}
	return owner, row, slot.links != 0, nil
}

func (s *store) findLink(id fileID) (linkCount, bool, error) {
	_, row, linked, err := s.attributes(id)
	if err != nil || !linked {
		return row, false, err
	}
	return row, true, nil
}

func (s *store) current(id fileID) (metaSlot, []attribute, error) {
	table := s.table(id)
	slot, found, err := table.slot(id)
	if err != nil {
		return metaSlot{}, nil, err
	}
	if !found {
		return metaSlot{}, nil, nil
	}
	mapping := table.current()
	if mapping == nil {
		return metaSlot{}, nil, unix.EIO
	}
	attrs, err := decodeAttributes(mapping.blob(slot.blobOff, slot.blobLen))
	if err != nil {
		return metaSlot{}, nil, err
	}
	return slot, attrs, nil
}

// write stores the slot and replaces the xattr blob when attrs is not nil.
func (s *store) write(id fileID, slot metaSlot, attrs []attribute) error {
	var blob []byte
	if attrs != nil {
		blob = encodeAttributes(attrs)
	}
	empty := !slot.has(metaFlagUID) && !slot.has(metaFlagGID) && slot.links == 0 && slot.blobLen == 0
	if empty && attrs != nil && len(attrs) == 0 {
		return s.table(id).put(id, slot, nil, true)
	}
	slot.dev, slot.ino = id.dev, id.ino
	return s.table(id).put(id, slot, blob, false)
}

func (s *store) setOwner(id fileID, uid, gid, defaultUID, defaultGID uint32) error {
	slot, attrs, err := s.current(id)
	if err != nil {
		return err
	}
	if uid != ^uint32(0) {
		slot.uid = uid
		if uid != defaultUID {
			slot.flags |= metaFlagUID
		} else {
			slot.flags &^= metaFlagUID
		}
	}
	if gid != ^uint32(0) {
		slot.gid = gid
		if gid != defaultGID {
			slot.flags |= metaFlagGID
		} else {
			slot.flags &^= metaFlagGID
		}
	}
	return s.write(id, slot, attrs)
}

// birth clears whatever a previous inode with this identity owned and records
// the owner of the new one in a single slot write.
func (s *store) birth(id fileID, uid, gid, defaultUID, defaultGID uint32) error {
	slot := metaSlot{dev: id.dev, ino: id.ino}
	if uid != ^uint32(0) && uid != defaultUID {
		slot.uid = uid
		slot.flags |= metaFlagUID
	}
	if gid != ^uint32(0) && gid != defaultGID {
		slot.gid = gid
		slot.flags |= metaFlagGID
	}
	if slot.flags == 0 {
		// Nothing to remember: a proven new inode must not inherit the previous
		// occupant's slot, and it must not reserve one of its own.
		return s.table(id).put(id, metaSlot{}, nil, true)
	}
	return s.table(id).put(id, slot, nil, false)
}

func (s *store) get(id fileID, name string, size uint64) (string, error) {
	_, attrs, err := s.current(id)
	if err != nil {
		return "", err
	}
	for _, item := range attrs {
		if item.name != name {
			continue
		}
		if size != 0 && uint64(len(item.value)) > size {
			return "", unix.ERANGE
		}
		return item.value, nil
	}
	return "", unix.ENODATA
}

func (s *store) set(id fileID, name, value string, flags uint32) error {
	if flags&^uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) != 0 || flags == uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) {
		return unix.EINVAL
	}
	if len(value) > linux.XATTR_SIZE_MAX {
		return unix.E2BIG
	}
	slot, attrs, err := s.current(id)
	if err != nil {
		return err
	}
	exists := false
	for index := range attrs {
		if attrs[index].name != name {
			continue
		}
		if flags&unix.XATTR_CREATE != 0 {
			return unix.EEXIST
		}
		attrs[index].value = value
		exists = true
		break
	}
	if !exists {
		if flags&unix.XATTR_REPLACE != 0 {
			return unix.ENODATA
		}
		attrs = append(attrs, attribute{name: name, value: value})
	}
	if name == linux.XATTR_SECURITY_CAPABILITY {
		slot.flags |= metaFlagObject
	}
	return s.write(id, slot, attrs)
}

func (s *store) remove(id fileID, name string, missingOK bool) error {
	slot, attrs, err := s.current(id)
	if err != nil {
		return err
	}
	found := false
	for index := range attrs {
		if attrs[index].name != name {
			continue
		}
		attrs = append(attrs[:index], attrs[index+1:]...)
		found = true
		break
	}
	if !found {
		if missingOK {
			return nil
		}
		return unix.ENODATA
	}
	if name == linux.XATTR_SECURITY_CAPABILITY {
		slot.flags &^= metaFlagObject
	}
	return s.write(id, slot, attrs)
}

func (s *store) list(id fileID) ([]string, error) {
	_, attrs, err := s.current(id)
	if err != nil {
		return nil, err
	}
	names := make([]string, 0, len(attrs))
	for _, item := range attrs {
		names = append(names, item.name)
	}
	return names, nil
}

func (s *store) changeLink(id fileID, row linkCount, count int64) error {
	slot, attrs, err := s.current(id)
	if err != nil {
		return err
	}
	slot.links = uint32(count)
	if count == 0 {
		slot.flags &^= metaFlagObject
		clear(slot.object[:])
	} else {
		copy(slot.object[:], decodeObject(row.object))
		slot.flags |= metaFlagObject
	}
	return s.write(id, slot, attrs)
}

func (s *store) insertLink(id fileID, row linkCount) error { return s.changeLink(id, row, row.count) }

func hexObject(object [16]byte) string { return hex.EncodeToString(object[:]) }

func decodeObject(object string) []byte {
	decoded, err := hex.DecodeString(object)
	if err != nil || len(decoded) != 16 {
		return nil
	}
	return decoded
}

// sync flushes this inode's table. Explicit guest fsync is the only caller; the
// hot path never waits for storage.
func (s *store) sync(id fileID) error { return s.syncBucket(id.bucket()) }

func (s *store) syncBucket(bucket uint8) error {
	mapping := s.tables[bucket].current()
	if mapping == nil {
		return nil
	}
	if err := unix.Msync(mapping.data, unix.MS_SYNC); err != nil {
		return err
	}
	s.state.markSynced(bucket, s.state.seq(bucket))
	return nil
}

// flush writes back every bucket that changed since its last sync. Shutdown is
// the only caller; the hot path never waits for storage.
func (s *store) flush() error {
	var failure error
	for index := 0; index < bucketCount; index++ {
		if s.dirty(uint8(index)) {
			failure = errors.Join(failure, s.syncBucket(uint8(index)))
		}
	}
	return failure
}

func (s *store) dirty(bucket uint8) bool {
	seq, synced := s.state.seq(bucket), s.state.synced(bucket)
	return seq != synced
}

func encodeAttributes(attrs []attribute) []byte {
	total := 4
	for _, item := range attrs {
		total += 6 + len(item.name) + len(item.value)
	}
	blob := make([]byte, 4, total)
	binary.LittleEndian.PutUint32(blob, uint32(len(attrs)))
	for _, item := range attrs {
		var header [6]byte
		binary.LittleEndian.PutUint16(header[:2], uint16(len(item.name)))
		binary.LittleEndian.PutUint32(header[2:], uint32(len(item.value)))
		blob = append(blob, header[:]...)
		blob = append(blob, item.name...)
		blob = append(blob, item.value...)
	}
	return blob
}

func decodeAttributes(blob []byte) ([]attribute, error) {
	if len(blob) == 0 {
		return nil, nil
	}
	if len(blob) < 4 {
		return nil, unix.EIO
	}
	count := binary.LittleEndian.Uint32(blob)
	offset := 4
	attrs := make([]attribute, 0, count)
	for index := uint32(0); index < count; index++ {
		if offset+6 > len(blob) {
			return nil, unix.EIO
		}
		nameLen := int(binary.LittleEndian.Uint16(blob[offset:]))
		valueLen := int(binary.LittleEndian.Uint32(blob[offset+2:]))
		offset += 6
		if offset+nameLen+valueLen > len(blob) {
			return nil, unix.EIO
		}
		attrs = append(attrs, attribute{
			name:  string(blob[offset : offset+nameLen]),
			value: string(blob[offset+nameLen : offset+nameLen+valueLen]),
		})
		offset += nameLen + valueLen
	}
	if offset != len(blob) {
		return nil, unix.EIO
	}
	return attrs, nil
}
