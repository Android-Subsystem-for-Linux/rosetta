//go:build linux || android

package appfs

import (
	"database/sql"
	"sync"

	"golang.org/x/sys/unix"
)

// maxCachedAttributesPerBucket bounds each shard locally so unrelated buckets
// do not share an eviction cliff. The total bound is bucketCount times this
// value.
const maxCachedAttributesPerBucket = 16

type inodeAttributes struct {
	owner  ownership
	links  linkCount
	linked bool

	// revision is the even bucket epoch at which the database row was read.
	// An entry is a hit only while the bucket still reports this epoch.
	revision int64
}

type metadataShard struct {
	mu         sync.Mutex
	attributes map[fileID]inodeAttributes
}

// initCache forces the first operations query: slot 0 may already hold an even
// epoch written by another process or a previous run.
func (s *store) initCache() {
	s.opsEpochCache.Store(invalidEpoch)
}

// refreshOperations returns whether file_operations is non-empty. The fast path
// only reads two atomics; refreshes are single-flighted. The epoch is sampled
// before the query and rechecked before publishing, so a commit that lands
// between the two is never cached as an empty table.
func (s *store) refreshOperations() (bool, error) {
	serial := s.opsEpoch()
	if serial&1 == 0 && s.opsEpochCache.Load() == serial {
		return s.opsPending.Load(), nil
	}
	s.opsMu.Lock()
	defer s.opsMu.Unlock()
	serial = s.opsEpoch()
	if serial&1 == 0 && s.opsEpochCache.Load() == serial {
		return s.opsPending.Load(), nil
	}
	var pending bool
	if err := s.scan(`SELECT EXISTS(SELECT 1 FROM file_operations)`, nil, &pending); err != nil {
		return false, s.err(err)
	}
	if serial&1 == 0 && s.opsEpoch() == serial {
		s.opsPending.Store(pending)
		s.opsEpochCache.Store(serial)
	}
	return pending, nil
}

// hasOperations revalidates recovery records as part of the existing bucket-lease
// acquisition. A cached empty operation table is valid only at its epoch; a
// non-empty table still needs the per-inode indexed query.
func (s *store) hasOperations(ids ...fileID) (bool, error) {
	pending, err := s.refreshOperations()
	if err != nil || !pending || len(ids) == 0 {
		return pending, err
	}
	scope, args := s.operationScope(ids)
	query := `SELECT EXISTS(SELECT 1 FROM file_operation_scopes s JOIN file_operations o ON o.operation_id=s.operation_id WHERE ` + scope + `)`
	err = s.scan(query, args, &pending)
	return pending, s.err(err)
}

// attributes reads owner and emulated-link state. The caller normally holds the
// inode's bucket lease, but correctness does not depend on it: the epoch is
// sampled before the query and rechecked before an entry is stored, so a
// concurrent commit either invalidates the new entry or makes it a miss later.
func (s *store) attributes(id fileID) (ownership, linkCount, bool, error) {
	bucket := id.bucket()
	shard := &s.metadata[bucket]
	serial := s.bucketEpoch(bucket)

	shard.mu.Lock()
	if serial&1 == 0 {
		if cached, ok := shard.attributes[id]; ok && cached.revision == serial {
			shard.mu.Unlock()
			return cached.owner, cached.links, cached.linked, nil
		}
	}
	shard.mu.Unlock()

	var owner ownership
	var object sql.NullString
	var count sql.NullInt64
	err := s.scan(`SELECT o.uid,o.gid,l.object_id,l.link_count FROM (SELECT 1) LEFT JOIN file_ownership o ON o.host_dev=? AND o.host_ino=? LEFT JOIN file_links l ON l.host_dev=? AND l.host_ino=?`, []any{int64(id.dev), int64(id.ino), int64(id.dev), int64(id.ino)}, &owner.uid, &owner.gid, &object, &count)
	if err != nil {
		return ownership{}, linkCount{}, false, s.err(err)
	}
	row := linkCount{id: id, object: object.String, count: count.Int64}
	if object.Valid && (!count.Valid || count.Int64 <= 0 || count.Int64 >= int64(^uint32(0))) {
		return ownership{}, linkCount{}, false, unix.EIO
	}

	shard.mu.Lock()
	if serial&1 == 0 && s.bucketEpoch(bucket) == serial {
		if len(shard.attributes) >= maxCachedAttributesPerBucket {
			clear(shard.attributes)
		}
		if shard.attributes == nil {
			shard.attributes = make(map[fileID]inodeAttributes)
		}
		shard.attributes[id] = inodeAttributes{owner: owner, links: row, linked: object.Valid, revision: serial}
	}
	shard.mu.Unlock()
	return owner, row, object.Valid, nil
}
