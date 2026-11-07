//go:build linux || android

package appfs

import (
	"context"
	"database/sql"

	"golang.org/x/sys/unix"
)

type inodeAttributes struct {
	owner  ownership
	links  linkCount
	linked bool
}

func (s *store) initMetadata() error {
	ctx := context.Background()
	var err error
	// data_version is comparable only on the same connection and does not
	// change for that connection's own commits. Keep this reader out of the
	// writer pool for the whole store lifetime.
	s.metadataReader, err = s.db.Conn(ctx)
	if err != nil {
		return err
	}
	s.metadataVersion, err = s.metadataReader.PrepareContext(ctx, `PRAGMA data_version`)
	if err != nil {
		return err
	}
	s.metadataPending, err = s.metadataReader.PrepareContext(ctx, `SELECT EXISTS(SELECT 1 FROM file_operations)`)
	if err != nil {
		return err
	}
	if err := s.metadataVersion.QueryRow().Scan(&s.metadataSerial); err != nil {
		return err
	}
	if err := s.metadataPending.QueryRow().Scan(&s.pending); err != nil {
		return err
	}
	s.metadata = make(map[fileID]inodeAttributes)
	return nil
}

// refreshMetadata runs after the caller acquires its bucket leases. Writers
// of those inodes cannot commit until the caller releases them; unrelated
// commits can only make the global invalidation more conservative.
func (s *store) refreshMetadata() (bool, error) {
	s.metadataMu.Lock()
	defer s.metadataMu.Unlock()
	var serial int64
	if err := s.metadataVersion.QueryRow().Scan(&serial); err != nil {
		return false, s.err(err)
	}
	if serial != s.metadataSerial {
		var pending bool
		if err := s.metadataPending.QueryRow().Scan(&pending); err != nil {
			return false, s.err(err)
		}
		clear(s.metadata)
		s.metadataSerial, s.pending = serial, pending
	}
	return s.pending, nil
}

// hasOperations revalidates attributes as part of the existing bucket-lease
// acquisition. A cached empty operation table is valid only at that version.
func (s *store) hasOperations(ids ...fileID) (bool, error) {
	pending, err := s.refreshMetadata()
	if err != nil || !pending || len(ids) == 0 {
		return pending, err
	}
	scope, args := s.operationScope(ids)
	query := `SELECT EXISTS(SELECT 1 FROM file_operation_scopes s JOIN file_operations o ON o.operation_id=s.operation_id WHERE ` + scope + `)`
	err = s.scan(query, args, &pending)
	return pending, s.err(err)
}

// attributes requires the bucket lease whose acquisition refreshed metadata.
// File.Stat keeps that lease through this read and still refreshes host statx.
func (s *store) attributes(id fileID) (ownership, linkCount, bool, error) {
	s.metadataMu.Lock()
	defer s.metadataMu.Unlock()
	if cached, ok := s.metadata[id]; ok {
		return cached.owner, cached.links, cached.linked, nil
	}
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
	// Match the default VFS dentry budget without another recency list. Even
	// a working set larger than this bound retains the empty-operation shortcut.
	if len(s.metadata) == defaultMaxCachedDentries {
		clear(s.metadata)
	}
	s.metadata[id] = inodeAttributes{owner: owner, links: row, linked: object.Valid}
	return owner, row, object.Valid, nil
}
