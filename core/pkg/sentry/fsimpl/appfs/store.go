//go:build linux || android

package appfs

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"io"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"unsafe"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/log"
	_ "modernc.org/sqlite"
)

type fileID struct{ dev, ino uint64 }

func (id fileID) MarshalJSON() ([]byte, error) { return json.Marshal([2]uint64{id.dev, id.ino}) }
func (id *fileID) UnmarshalJSON(data []byte) error {
	var values []uint64
	if err := json.Unmarshal(data, &values); err != nil {
		return err
	}
	if len(values) != 2 {
		return unix.EINVAL
	}
	id.dev, id.ino = values[0], values[1]
	return nil
}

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

// SQLite is authoritative across all users of a real host inode. The metadata
// cache is revalidated while the caller holds the inode's bucket lease.
type store struct {
	db      *sql.DB
	readMu  sync.Mutex
	reads   map[string]*sql.Stmt
	writeMu sync.Mutex
	writer  *writeConnection

	metadataMu     sync.Mutex
	metadataSerial int64
	pending        bool
	metadata       map[fileID]inodeAttributes

	// Even revisions are fully published; odd revisions require fresh reads.
	// SQLite serializes transaction starts; completion publishes only its own revision.
	revisionFile *os.File
	revision     []byte
}

func openStore(path string, resources assets.Resources) (*store, error) {
	// WAL 模式切换不受 busy_timeout 覆盖；只在打开连接与执行 schema 期间
	// 串行化各 Sentry 进程。锁加在所在目录上：若另开 filesystem.db 的 FD，
	// 关闭它会解除本进程在该 inode 上的全部 POSIX 锁，包括 SQLite 的读锁。
	initializer, err := os.Open(filepath.Dir(path))
	if err != nil {
		return nil, err
	}
	defer func() { _ = initializer.Close() }()
	if err := unix.Flock(int(initializer.Fd()), unix.LOCK_EX); err != nil {
		return nil, err
	}
	pragmas := url.Values{"_pragma": {"journal_mode(WAL)", "busy_timeout(5000)", "synchronous(NORMAL)", "foreign_keys(ON)"}}
	dsn := (&url.URL{Scheme: "file", Path: path, RawQuery: pragmas.Encode()}).String()
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, err
	}
	// The primary connection retains plans and also serves single-row reads.
	// It counts toward both the four-connection and two-retained-connection budgets.
	db.SetMaxOpenConns(4)
	db.SetMaxIdleConns(1)
	if err := Apply(context.Background(), db, resources); err != nil {
		_ = db.Close()
		return nil, err
	}
	store := &store{db: db}
	if err := store.openRevision(filepath.Join(filepath.Dir(path), "filesystem.revision")); err != nil {
		_ = store.close()
		return nil, err
	}
	writer, err := db.Conn(context.Background())
	if err != nil {
		_ = store.close()
		return nil, err
	}
	store.writer = &writeConnection{conn: writer}
	if err := store.initMetadata(); err != nil {
		_ = store.close()
		return nil, err
	}
	return store, nil
}

const revisionSize = 8

// openRevision maps the shared commit counter. Every Sentry process opening the
// same data directory shares the page, so a commit anywhere invalidates the
// metadata cache everywhere without a SQL round trip per lease.
func (s *store) openRevision(path string) error {
	file, err := os.OpenFile(path, os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return err
	}
	info, err := file.Stat()
	if err != nil {
		_ = file.Close()
		return err
	}
	if info.Size() < revisionSize {
		if err := file.Truncate(revisionSize); err != nil {
			_ = file.Close()
			return err
		}
	}
	// The mapping starts at a page boundary, so the first word is aligned.
	revision, err := unix.Mmap(int(file.Fd()), 0, revisionSize, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = file.Close()
		return err
	}
	s.revisionFile, s.revision = file, revision
	return nil
}

func (s *store) revisionSerial() int64 {
	return atomic.LoadInt64((*int64)(unsafe.Pointer(unsafe.SliceData(s.revision))))
}

// beginRevision runs before COMMIT while SQLite's writer lock is held.
// A previous writer may still be publishing completion after its COMMIT.
func (s *store) beginRevision() int64 {
	word := (*int64)(unsafe.Pointer(unsafe.SliceData(s.revision)))
	for {
		previous := atomic.LoadInt64(word)
		serial := previous + 1 + (previous & 1)
		if atomic.CompareAndSwapInt64(word, previous, serial) {
			return serial
		}
	}
}

// finishRevision cannot publish a later writer's still-active transaction.
func (s *store) finishRevision(serial int64) {
	atomic.CompareAndSwapInt64((*int64)(unsafe.Pointer(unsafe.SliceData(s.revision))), serial, serial+1)
}

func (s *store) close() error {
	s.metadataMu.Lock()
	defer s.metadataMu.Unlock()
	s.readMu.Lock()
	defer s.readMu.Unlock()
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	var failure error
	if s.writer != nil {
		failure = errors.Join(failure, s.writer.close())
	}
	if s.revision != nil {
		failure = errors.Join(failure, unix.Munmap(s.revision))
	}
	if s.revisionFile != nil {
		failure = errors.Join(failure, s.revisionFile.Close())
	}
	for _, statement := range s.reads {
		failure = errors.Join(failure, statement.Close())
	}
	return errors.Join(failure, s.db.Close())
}

func (s *store) prepared(query string) (*sql.Stmt, error) {
	s.readMu.Lock()
	defer s.readMu.Unlock()
	if statement := s.reads[query]; statement != nil {
		return statement, nil
	}
	statement, err := s.db.Prepare(query)
	if err != nil {
		return nil, err
	}
	if s.reads == nil {
		s.reads = make(map[string]*sql.Stmt)
	}
	s.reads[query] = statement
	return statement, nil
}

func (s *store) scan(query string, args []any, values ...any) error {
	// Idle primary reads avoid opening another connection in sequential work.
	// Busy writers do not hold up readers; they use the remaining pool slots.
	if s.writeMu.TryLock() {
		defer s.writeMu.Unlock()
		return s.writer.scan(query, args, values...)
	}
	statement, err := s.prepared(query)
	if err != nil {
		return err
	}
	return statement.QueryRow(args...).Scan(values...)
}

func (s *store) query(query string, args ...any) (*sql.Rows, error) {
	statement, err := s.prepared(query)
	if err != nil {
		return nil, err
	}
	return statement.Query(args...)
}

func (s *store) write(action func(*writeConnection) error) error {
	s.writeMu.Lock()
	defer s.writeMu.Unlock()
	c := s.writer
	if _, err := c.exec("BEGIN IMMEDIATE"); err != nil {
		return s.err(err)
	}
	if err := action(c); err != nil {
		_, rollbackErr := c.exec("ROLLBACK")
		return s.err(errors.Join(err, rollbackErr))
	}
	serial := s.beginRevision()
	if _, err := c.exec("COMMIT"); err != nil {
		_, rollbackErr := c.exec("ROLLBACK")
		if rollbackErr == nil {
			s.finishRevision(serial)
		}
		return s.err(errors.Join(err, rollbackErr))
	}
	s.finishRevision(serial)
	return nil
}

func (s *store) setOwner(id fileID, uid, gid, defaultUID, defaultGID uint32) error {
	return s.write(func(c *writeConnection) error {
		if err := s.setOwnerIn(c, id, uid, gid, defaultUID, defaultGID); err != nil {
			return err
		}
		_, err := c.exec("DELETE FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?", int64(id.dev), int64(id.ino), linux.XATTR_SECURITY_CAPABILITY)
		return err
	})
}

func (s *store) setOwnerIn(c *writeConnection, id fileID, uid, gid, defaultUID, defaultGID uint32) error {
	var owner ownership
	err := c.scan(`SELECT uid,gid FROM file_ownership WHERE host_dev=? AND host_ino=?`, []any{int64(id.dev), int64(id.ino)}, &owner.uid, &owner.gid)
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
		_, err = c.exec(`DELETE FROM file_ownership WHERE host_dev=? AND host_ino=?`, int64(id.dev), int64(id.ino))
		return err
	}
	_, err = c.exec(`INSERT INTO file_ownership(host_dev,host_ino,uid,gid) VALUES(?,?,?,?) ON CONFLICT(host_dev,host_ino) DO UPDATE SET uid=excluded.uid,gid=excluded.gid`, int64(id.dev), int64(id.ino), owner.uid, owner.gid)
	return err
}

// birth runs inside the decision transaction of an exclusive native creation.
func (s *store) birth(c *writeConnection, id fileID, uid, gid, defaultUID, defaultGID uint32) error {
	for _, table := range []string{"file_ownership", "file_xattrs", "file_links"} {
		if _, err := c.exec("DELETE FROM "+table+" WHERE host_dev=? AND host_ino=?", int64(id.dev), int64(id.ino)); err != nil {
			return err
		}
	}
	// A proven new inode cannot still have an old FD or mapping. Remove only
	// obsolete DAC recovery records for that exact identity, never by bucket.
	if _, err := c.exec(`DELETE FROM file_operations WHERE kind=? AND operation_id IN (SELECT operation_id FROM file_operation_scopes WHERE host_dev=? AND host_ino=?)`, operationDAC, int64(id.dev), int64(id.ino)); err != nil {
		return err
	}
	return s.setOwnerIn(c, id, uid, gid, defaultUID, defaultGID)
}

func (s *store) get(id fileID, name string, size uint64) (string, error) {
	var value string
	err := s.scan(`SELECT value FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?`, []any{int64(id.dev), int64(id.ino), name}, &value)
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
	return s.write(func(c *writeConnection) error {
		var exists bool
		if err := c.scan(`SELECT EXISTS(SELECT 1 FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?)`, []any{int64(id.dev), int64(id.ino), name}, &exists); err != nil {
			return err
		}
		if flags&unix.XATTR_CREATE != 0 && exists {
			return unix.EEXIST
		}
		if flags&unix.XATTR_REPLACE != 0 && !exists {
			return unix.ENODATA
		}
		_, err := c.exec(`INSERT INTO file_xattrs(host_dev,host_ino,name,value) VALUES(?,?,?,?)
            ON CONFLICT(host_dev,host_ino,name) DO UPDATE SET value=excluded.value`, int64(id.dev), int64(id.ino), name, []byte(value))
		return err
	})
}

func (s *store) remove(id fileID, name string, missingOK bool) error {
	if missingOK {
		// KillPriv is common on ordinary writes. Check the shared index, not a
		// process-local absence flag; an absent value needs no writer lock.
		var exists bool
		if err := s.scan(`SELECT EXISTS(SELECT 1 FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?)`, []any{int64(id.dev), int64(id.ino), name}, &exists); err != nil {
			return s.err(err)
		}
		if !exists {
			return nil
		}
	}
	return s.write(func(c *writeConnection) error {
		result, err := c.exec(`DELETE FROM file_xattrs WHERE host_dev=? AND host_ino=? AND name=?`, int64(id.dev), int64(id.ino), name)
		if err != nil {
			return err
		}
		n, err := result.RowsAffected()
		if err != nil {
			return err
		}
		if n == 0 && !missingOK {
			return unix.ENODATA
		}
		return nil
	})
}

func (s *store) list(id fileID) ([]string, error) {
	rows, err := s.query(`SELECT name FROM file_xattrs WHERE host_dev=? AND host_ino=? ORDER BY name`, int64(id.dev), int64(id.ino))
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
	err := s.scan(`SELECT object_id,link_count FROM file_links WHERE host_dev=? AND host_ino=?`, []any{int64(id.dev), int64(id.ino)}, &row.object, &row.count)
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
	err := s.scan(`SELECT host_dev,host_ino,link_count FROM file_links WHERE object_id=?`, []any{object}, &dev, &ino, &row.count)
	if err != nil {
		return row, s.err(err)
	}
	row.id = fileID{uint64(dev), uint64(ino)}
	if row.count <= 0 || row.count >= int64(^uint32(0)) {
		return row, unix.EIO
	}
	return row, nil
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
	log.Warningf("appfs database failed: %v", err)
	return unix.EIO
}

func (s *store) startOperation(op *operation, ids ...fileID) error {
	payload, err := json.Marshal(op)
	if err != nil {
		return err
	}
	return s.write(func(c *writeConnection) error {
		if _, err := c.exec(`INSERT INTO file_operations(operation_id,kind,committed,payload) VALUES(?,?,0,?)`, op.ID, op.Kind, string(payload)); err != nil {
			return err
		}
		return s.scopeOperation(c, op.ID, ids...)
	})
}

func (s *store) scopeOperation(c *writeConnection, operationID string, ids ...fileID) error {
	ctx := context.Background()
	statement, err := c.statement(`INSERT OR IGNORE INTO file_operation_scopes(operation_id,host_dev,host_ino) VALUES(?,?,?)`)
	if err != nil {
		return err
	}
	seen := make(map[fileID]struct{}, len(ids))
	for _, id := range ids {
		if id.ino == 0 {
			return unix.EINVAL
		}
		if _, duplicate := seen[id]; duplicate {
			continue
		}
		seen[id] = struct{}{}
		if _, err := statement.ExecContext(ctx, operationID, int64(id.dev), int64(id.ino)); err != nil {
			return err
		}
	}
	return nil
}

func (s *store) commitOperation(op *operation, keep bool, action func(*writeConnection) error) error {
	payload, err := json.Marshal(op)
	if err != nil {
		return err
	}
	return s.write(func(c *writeConnection) error {
		if action != nil {
			if err := action(c); err != nil {
				return err
			}
		}
		if keep {
			if op.Created.ino != 0 {
				if err := s.scopeOperation(c, op.ID, op.Created); err != nil {
					return err
				}
			}
			_, err := c.exec(`UPDATE file_operations SET committed=1,payload=? WHERE operation_id=?`, string(payload), op.ID)
			return err
		}
		_, err := c.exec(`DELETE FROM file_operations WHERE operation_id=?`, op.ID)
		return err
	})
}

func (s *store) finishOperation(id string) error {
	return s.write(func(c *writeConnection) error {
		_, err := c.exec(`DELETE FROM file_operations WHERE operation_id=?`, id)
		return err
	})
}

func (s *store) operationScope(ids []fileID) (string, []any) {
	clauses := make([]string, 0, len(ids))
	args := make([]any, 0, len(ids)*2)
	for _, id := range ids {
		clauses = append(clauses, "(s.host_dev=? AND s.host_ino=?)")
		args = append(args, int64(id.dev), int64(id.ino))
	}
	return strings.Join(clauses, " OR "), args
}

func (s *store) operations(ids ...fileID) ([]*operation, error) {
	query := `SELECT o.operation_id,o.kind,o.committed,o.payload FROM file_operations o`
	var args []any
	if len(ids) > 0 {
		var scope string
		scope, args = s.operationScope(ids)
		query += ` WHERE o.operation_id IN (SELECT s.operation_id FROM file_operation_scopes s WHERE ` + scope + `)`
	}

	query += ` ORDER BY o.rowid DESC`
	rows, err := s.query(query, args...)
	if err != nil {
		return nil, s.err(err)
	}
	defer func() { _ = rows.Close() }()
	var result []*operation
	for rows.Next() {
		var id, payload string
		var kind int
		var committed bool
		if err := rows.Scan(&id, &kind, &committed, &payload); err != nil {
			return nil, s.err(err)
		}
		op, err := s.decodeOperation(id, kind, committed, payload)
		if err != nil {
			return nil, err
		}
		result = append(result, op)
	}
	return result, s.err(rows.Err())
}

func (s *store) operation(id string) (*operation, bool, error) {
	// This path runs only after an uncertain commit, outside its transaction.
	var kind int
	var committed bool
	var payload string
	err := s.scan(`SELECT kind,committed,payload FROM file_operations WHERE operation_id=?`, []any{id}, &kind, &committed, &payload)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, false, nil
	}
	if err != nil {
		return nil, false, s.err(err)
	}
	op, err := s.decodeOperation(id, kind, committed, payload)
	return op, err == nil, err
}

func (s *store) insertLinkIn(c *writeConnection, row linkCount) error {
	_, err := c.exec(`INSERT INTO file_links(object_id,host_dev,host_ino,link_count) VALUES(?,?,?,?)`, row.object, int64(row.id.dev), int64(row.id.ino), row.count)
	return err
}

func (s *store) changeLinkIn(c *writeConnection, row linkCount, count int64) error {
	var result sql.Result
	var err error
	if count == 0 {
		result, err = c.exec(`DELETE FROM file_links WHERE object_id=? AND link_count=?`, row.object, row.count)
	} else {
		result, err = c.exec(`UPDATE file_links SET link_count=? WHERE object_id=? AND link_count=?`, count, row.object, row.count)
	}
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err != nil {
		return err
	}
	if n != 1 {
		return unix.EIO
	}
	return nil
}

// Explicit guest fsync also synchronizes virtual attributes through SQLite.
// FULL checkpoint reports contention; it must never become a fake success.
func (s *store) sync() error {
	var busy, frames, checkpointed int
	if err := s.scan(`PRAGMA wal_checkpoint(FULL)`, nil, &busy, &frames, &checkpointed); err != nil {
		return s.err(err)
	}
	if busy != 0 {
		return unix.EBUSY
	}
	return nil
}

func (s *store) decodeOperation(id string, kind int, committed bool, payload string) (*operation, error) {
	var op operation
	decoder := json.NewDecoder(strings.NewReader(payload))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&op); err != nil {
		return nil, s.err(err)
	}
	if err := decoder.Decode(new(any)); err != io.EOF {
		return nil, unix.EIO
	}
	if op.ID != id || op.Kind != kind || op.validate() != nil {
		return nil, unix.EIO
	}
	op.Committed = committed
	return &op, nil
}
