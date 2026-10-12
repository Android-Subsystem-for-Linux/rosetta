//go:build linux || android

package hostfs

import (
	"context"
	"database/sql"
	"errors"
	"net/url"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/database"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/log"
	_ "modernc.org/sqlite"
)

type fileID struct{ dev, ino uint64 }

// bucket is FNV-1a64 over little-endian dev followed by little-endian ino.
// The low byte selects index 0..255 (directory name is index+1, decimal).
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

type ownership struct{ uid, gid sql.NullInt64 }
type linkCount struct {
	object string
	id     fileID
	count  int64
}

// store is the shared attribute source for real host inodes. A container or a
// process-local File is not an attribute owner and does not cache their values.
type store struct{ db *sql.DB }

func openStore(path string, resources assets.Resources) (*store, error) {
	pragmas := url.Values{"_pragma": {"journal_mode(WAL)", "busy_timeout(5000)", "synchronous(NORMAL)", "foreign_keys(ON)"}}
	dsn := (&url.URL{Scheme: "file", Path: path, RawQuery: pragmas.Encode()}).String()
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(4)
	if err := database.Apply(context.Background(), db, resources); err != nil {
		_ = db.Close()
		return nil, err
	}
	return &store{db: db}, nil
}

func (s *store) close() error { return s.db.Close() }

func (s *store) owner(id fileID) (ownership, error) {
	var owner ownership
	err := s.db.QueryRow(`SELECT uid,gid FROM file_ownership WHERE host_dev=? AND host_ino=?`, int64(id.dev), int64(id.ino)).Scan(&owner.uid, &owner.gid)
	if errors.Is(err, sql.ErrNoRows) {
		return ownership{}, nil
	}
	return owner, s.err(err)
}

func (s *store) write(action func(*sql.Conn) error) error {
	ctx := context.Background()
	c, err := s.db.Conn(ctx)
	if err != nil {
		return s.err(err)
	}
	defer func() { _ = c.Close() }()
	if _, err := c.ExecContext(ctx, "BEGIN IMMEDIATE"); err != nil {
		return s.err(err)
	}
	if err := action(c); err != nil {
		_, _ = c.ExecContext(ctx, "ROLLBACK")
		return s.err(err)
	}
	if _, err := c.ExecContext(ctx, "COMMIT"); err != nil {
		_, _ = c.ExecContext(ctx, "ROLLBACK")
		return s.err(err)
	}
	return nil
}

func (s *store) setOwner(id fileID, uid, gid, defaultUID, defaultGID uint32) error {
	return s.write(func(c *sql.Conn) error {
		var owner ownership
		err := c.QueryRowContext(context.Background(), `SELECT uid,gid FROM file_ownership WHERE host_dev=? AND host_ino=?`, int64(id.dev), int64(id.ino)).Scan(&owner.uid, &owner.gid)
		if err != nil && !errors.Is(err, sql.ErrNoRows) {
			return err
		}
		if uid != ^uint32(0) {
			owner.uid = sql.NullInt64{Int64: int64(uid), Valid: uid != defaultUID}
		}
		if gid != ^uint32(0) {
			owner.gid = sql.NullInt64{Int64: int64(gid), Valid: gid != defaultGID}
		}
		if !owner.uid.Valid && !owner.gid.Valid {
			_, err := c.ExecContext(context.Background(), `DELETE FROM file_ownership WHERE host_dev=? AND host_ino=?`, int64(id.dev), int64(id.ino))
			return err
		}
		_, err = c.ExecContext(context.Background(), `INSERT INTO file_ownership(host_dev,host_ino,uid,gid)
            VALUES(?,?,?,?) ON CONFLICT(host_dev,host_ino) DO UPDATE SET uid=excluded.uid,gid=excluded.gid`,
			int64(id.dev), int64(id.ino), owner.uid, owner.gid)
		return err
	})
}

// created is called only after native exclusive creation, never during mount,
// lookup, container startup, or l2s alias creation. Existing inodes retain all
// their attributes even when no container exists.
func (s *store) created(id fileID) error {
	return s.write(func(c *sql.Conn) error {
		for _, table := range []string{"file_ownership", "file_xattrs", "file_links"} {
			if _, err := c.ExecContext(context.Background(), "DELETE FROM "+table+" WHERE host_dev=? AND host_ino=?", int64(id.dev), int64(id.ino)); err != nil {
				return err
			}
		}
		return nil
	})
}

func (s *store) get(id fileID, name string, size uint64) (string, error) {
	var value string
	err := s.db.QueryRow(`SELECT value FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?`, int64(id.dev), int64(id.ino), name).Scan(&value)
	if errors.Is(err, sql.ErrNoRows) {
		return "", unix.ENODATA
	}
	if err != nil {
		return "", s.err(err)
	}
	if size != 0 && uint64(len(value)) > size {
		return "", unix.ERANGE
	}
	return value, nil
}

func (s *store) set(id fileID, name, value string, flags uint32) error {
	if flags&^uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) != 0 || flags == uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) {
		return unix.EINVAL
	}
	if len(value) > linux.XATTR_SIZE_MAX {
		return unix.E2BIG
	}
	return s.write(func(c *sql.Conn) error {
		var exists bool
		if err := c.QueryRowContext(context.Background(), `SELECT EXISTS(SELECT 1 FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?)`, int64(id.dev), int64(id.ino), name).Scan(&exists); err != nil {
			return err
		}
		if flags&unix.XATTR_CREATE != 0 && exists {
			return unix.EEXIST
		}
		if flags&unix.XATTR_REPLACE != 0 && !exists {
			return unix.ENODATA
		}
		_, err := c.ExecContext(context.Background(), `INSERT INTO file_xattrs(host_dev,host_ino,name,value) VALUES(?,?,?,?)
            ON CONFLICT(host_dev,host_ino,name) DO UPDATE SET value=excluded.value`, int64(id.dev), int64(id.ino), name, []byte(value))
		return err
	})
}

func (s *store) remove(id fileID, name string, missingOK bool) error {
	if missingOK {
		// KillPriv is common on ordinary writes. Check the shared index, not a
		// process-local absence flag; an absent value needs no writer lock.
		var exists bool
		if err := s.db.QueryRow(`SELECT EXISTS(SELECT 1 FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?)`, int64(id.dev), int64(id.ino), name).Scan(&exists); err != nil {
			return s.err(err)
		}
		if !exists {
			return nil
		}
	}
	result, err := s.db.Exec(`DELETE FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?`, int64(id.dev), int64(id.ino), name)
	if err != nil {
		return s.err(err)
	}
	n, err := result.RowsAffected()
	if err != nil {
		return s.err(err)
	}
	if n == 0 && !missingOK {
		return unix.ENODATA
	}
	return nil
}

func (s *store) list(id fileID) ([]string, error) {
	rows, err := s.db.Query(`SELECT name FROM file_xattrs WHERE host_dev=? AND host_ino=? ORDER BY name`, int64(id.dev), int64(id.ino))
	if err != nil {
		return nil, s.err(err)
	}
	defer func() { _ = rows.Close() }()
	var names []string
	for rows.Next() {
		var name string
		if err := rows.Scan(&name); err != nil {
			return nil, s.err(err)
		}
		names = append(names, name)
	}
	return names, s.err(rows.Err())
}

func (s *store) findLink(id fileID) (linkCount, bool, error) {
	row := linkCount{id: id}
	err := s.db.QueryRow(`SELECT object_id,link_count FROM file_links WHERE host_dev=? AND host_ino=?`, int64(id.dev), int64(id.ino)).Scan(&row.object, &row.count)
	if errors.Is(err, sql.ErrNoRows) {
		return row, false, nil
	}
	if err != nil {
		return row, false, s.err(err)
	}
	if row.count <= 0 || row.count >= int64(^uint32(0)) {
		return row, false, unix.EIO
	}
	return row, true, nil
}

func (s *store) findObject(object string) (linkCount, error) {
	row := linkCount{object: object}
	var dev, ino int64
	err := s.db.QueryRow(`SELECT host_dev,host_ino,link_count FROM file_links WHERE object_id=?`, object).Scan(&dev, &ino, &row.count)
	if err != nil {
		return row, s.err(err)
	}
	row.id = fileID{uint64(dev), uint64(ino)}
	if row.count <= 0 || row.count >= int64(^uint32(0)) {
		return row, unix.EIO
	}
	return row, nil
}

func (s *store) insertLink(row linkCount) error {
	_, err := s.db.Exec(`INSERT INTO file_links(object_id,host_dev,host_ino,link_count) VALUES(?,?,?,?)`, row.object, int64(row.id.dev), int64(row.id.ino), row.count)
	return s.err(err)
}

func (s *store) changeLink(row linkCount, count int64) error {
	var result sql.Result
	var err error
	if count == 0 {
		result, err = s.db.Exec(`DELETE FROM file_links WHERE object_id=? AND link_count=?`, row.object, row.count)
	} else {
		result, err = s.db.Exec(`UPDATE file_links SET link_count=? WHERE object_id=? AND link_count=?`, count, row.object, row.count)
	}
	if err != nil {
		return s.err(err)
	}
	n, err := result.RowsAffected()
	if err != nil || n != 1 {
		return unix.EIO
	}
	return nil
}

func (s *store) err(err error) error {
	if err == nil {
		return nil
	}
	var errno unix.Errno
	if errors.As(err, &errno) {
		return errno
	}
	var coded interface{ Code() int }
	if errors.As(err, &coded) {
		switch coded.Code() & 255 {
		case 5, 6:
			return unix.EBUSY
		case 13:
			return unix.ENOSPC
		}
	}
	log.Warningf("HostFS database failed: %v", err)
	return unix.EIO
}
