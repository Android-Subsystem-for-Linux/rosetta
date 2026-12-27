//go:build linux || android

package decorfs

import (
	"encoding/binary"
	"encoding/hex"
	"errors"
	"math"
	"path/filepath"
	"slices"
	"strconv"

	"golang.org/x/sys/unix"
)

const xattrSizeMax = 65536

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

func openStore(privateRoot, bucketsRoot string) (*store, error) {
	state, err := openStateFile(filepath.Join(privateRoot, "state"))
	if err != nil {
		return nil, err
	}
	s := &store{state: state, root: privateRoot}
	for index := range s.tables {
		dir := filepath.Join(bucketsRoot, bucketName(uint8(index)))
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

// hasSlot reports whether id currently has a metadata slot. When the bucket has
// never been created, this returns false with a single bitmap test.
func (s *store) hasSlot(id fileID) (bool, error) {
	if !s.state.created(id.bucket()) {
		return false, nil
	}
	_, found, err := s.table(id).slot(id)
	return found, err
}

func (s *store) hasCap(id fileID) (bool, error) {
	bucket := id.bucket()
	if s.state.capTotal() == 0 || s.state.bucketCap(bucket) == 0 {
		return false, nil
	}
	slot, found, err := s.table(id).slot(id)
	if err != nil || !found {
		return false, err
	}
	return slot.has(metaFlagCap), nil
}

func (s *store) attributes(id fileID) (ownership, linkCount, bool, bool, error) {
	row := linkCount{id: id}
	if !s.state.created(id.bucket()) {
		return ownership{}, row, false, false, nil
	}
	slot, found, err := s.table(id).slot(id)
	if err != nil {
		return ownership{}, row, false, false, err
	}
	if !found {
		return ownership{}, row, false, false, nil
	}
	owner := ownership{uid: slot.uid, gid: slot.gid, hasUID: slot.has(metaFlagUID), hasGID: slot.has(metaFlagGID)}
	if slot.links != 0 {
		row.count = int64(slot.links)
		row.object = hex.EncodeToString(slot.object[:])
		if row.count <= 0 || row.count >= int64(^uint32(0)) {
			return ownership{}, linkCount{}, false, false, unix.EIO
		}
	}
	return owner, row, slot.links != 0, slot.has(metaFlagXattr), nil
}

func (s *store) findLink(id fileID) (linkCount, bool, error) {
	_, row, linked, _, err := s.attributes(id)
	if err != nil || !linked {
		return row, false, err
	}
	return row, true, nil
}

func (s *store) current(id fileID) (metaSlot, []attribute, error) {
	if !s.state.created(id.bucket()) {
		return metaSlot{}, nil, nil
	}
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

func (s *store) putSlot(id fileID, slot metaSlot, blob []byte, remove bool) error {
	prev, existed, err := s.table(id).put(id, slot, blob, remove)
	if err != nil {
		return err
	}
	hadCap := existed && prev.has(metaFlagCap)
	hasCap := !remove && slot.has(metaFlagCap)
	bucket := id.bucket()
	switch {
	case !hadCap && hasCap:
		s.state.addCap(bucket, +1)
	case hadCap && !hasCap:
		s.state.addCap(bucket, -1)
	}
	s.state.bumpAttr(bucket)
	return nil
}

func (s *store) write(id fileID, slot metaSlot, attrs []attribute) error {
	slot.flags &^= metaFlagCap | metaFlagXattr
	if len(attrs) == 0 {
		return s.putSlot(id, slot, []byte{}, slot.flags == 0 && slot.links == 0)
	}
	slot.flags |= metaFlagXattr
	for _, item := range attrs {
		if item.name == xattrSecurityCapability {
			slot.flags |= metaFlagCap
			break
		}
	}
	return s.putSlot(id, slot, encodeAttributes(attrs), false)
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
	return s.write(id, slot, withoutAttribute(attrs, xattrSecurityCapability))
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
	return s.putSlot(id, slot, nil, slot.flags == 0)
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

func (s *store) allXattrs(id fileID) (map[string]string, error) {
	_, attrs, err := s.current(id)
	if err != nil || len(attrs) == 0 {
		return nil, err
	}
	out := make(map[string]string, len(attrs))
	for _, item := range attrs {
		out[item.name] = item.value
	}
	return out, nil
}

func (s *store) set(id fileID, name, value string, flags uint32) error {
	if flags&^uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) != 0 || flags == uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) {
		return unix.EINVAL
	}
	if len(name) == 0 || len(name) > math.MaxUint16 {
		return unix.EINVAL
	}
	if len(value) > xattrSizeMax {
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
	return s.write(id, slot, attrs)
}

func withoutAttribute(attrs []attribute, name string) []attribute {
	for i, item := range attrs {
		if item.name == name {
			return slices.Delete(attrs, i, i+1)
		}
	}
	return attrs
}

func (s *store) remove(id fileID, name string, missingOK bool) error {
	slot, attrs, err := s.current(id)
	if err != nil {
		return err
	}
	remaining := withoutAttribute(attrs, name)
	if len(remaining) == len(attrs) {
		if missingOK {
			return nil
		}
		return unix.ENODATA
	}
	return s.write(id, slot, remaining)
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
		clear(slot.object[:])
	} else {
		copy(slot.object[:], decodeObject(row.object))
	}
	return s.write(id, slot, attrs)
}

func (s *store) insertLink(id fileID, row linkCount) error { return s.changeLink(id, row, row.count) }

func decodeObject(object string) []byte {
	decoded, err := hex.DecodeString(object)
	if err != nil || len(decoded) != 16 {
		return nil
	}
	return decoded
}

// syncBucket runs under the bucket lease, which binds the mapping and the
// acknowledged writes of every process to the same table throughout msync.
func (s *store) syncBucket(index uint8) error {
	table := s.tables[index]
	if err := table.attach(); err != nil {
		return err
	}
	return table.sync()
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
	if uint64(count)*6 > uint64(len(blob)-4) {
		return nil, unix.EIO
	}
	offset := 4
	attrs := make([]attribute, 0, count)
	for range count {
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
