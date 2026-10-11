// Package cache serves container-scoped immutable objects over native D-Bus.
package cache

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"net/url"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"time"

	"golang.org/x/sys/unix"
	_ "modernc.org/sqlite"
)

// 每条 Load/Store/Remove 结果的线上状态值,含义见 docs/storage/cache/protocol.md。
const (
	statusOK          byte = 0 // Load: Hit; Store: Accepted; Remove: Removed
	statusNotApplied  byte = 1 // Load: Miss; Store: AlreadyPresent; Remove: Missing
	statusBusy        byte = 2 // 队列或待落盘预算已满
	statusUnavailable byte = 3 // 缓存已关闭或内容无法返回
)

const (
	MaximumEntries = 64
	MaximumBytes   = 1 << 20
	pendingBytes   = 32 << 20
	pendingObjects = 4096
	diskBytes      = 256 << 20
	diskObjects    = 16384
)

type Query struct {
	Group, Key string
}
type Result struct {
	Status byte
	Count  uint32
}
type Entry struct {
	Query          uint32
	Group, Key     string
	FD             uint32
	Offset, Length uint64
}
type StorageEntry struct {
	Group, Key     string
	Offset, Length uint64
}
type Key struct{ Group, Key string }

// LoadResult owns the files until the ordinary D-Bus reply has been sent.
type LoadResult struct {
	Results    []Result
	Entries    []Entry
	Files      []*os.File
	references []*contentReference
}

func (r *LoadResult) Close() {
	for _, reference := range r.references {
		reference.close()
	}
	r.Files = nil
	r.references = nil
}

// One original payload descriptor backs the ranges of a Store batch.
type payload struct {
	mu         sync.Mutex
	file       *os.File
	references int
	capacity   uint64
}

func (p *payload) acquire() { p.mu.Lock(); p.references++; p.mu.Unlock() }
func (p *payload) release() {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.references--
	if p.references == 0 {
		_ = p.file.Close()
		p.file = nil
	}
}
func (p *payload) retain() (*os.File, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.file == nil {
		return nil, os.ErrClosed
	}
	p.references++
	return p.file, nil
}

// Pending views retain their original payload; disk views own their open file.
// Neither may be released before the ordinary reply has finished sending.
type contentReference struct {
	file             *os.File
	payload          *payload
	offset, capacity uint64
}

func (r *contentReference) close() {
	if r.payload != nil {
		r.payload.release()
	} else {
		_ = r.file.Close()
	}
}

type object struct {
	key            Key
	path           string
	length, offset uint64
	mu             sync.Mutex
	payload        *payload
	removed        bool
	access         atomic.Int64
	flushed        atomic.Int64
}

func (o *object) snapshot(root string) (*contentReference, error) {
	o.mu.Lock()
	if o.removed {
		o.mu.Unlock()
		return nil, os.ErrNotExist
	}
	if o.payload != nil {
		file, err := o.payload.retain()
		view := &contentReference{file: file, payload: o.payload, offset: o.offset, capacity: o.payload.capacity}
		o.mu.Unlock()
		if err != nil {
			return nil, err
		}
		return view, nil
	}
	o.mu.Unlock()
	file, err := os.Open(filepath.Join(root, o.path))
	if err != nil {
		return nil, err
	}
	capacity, err := fileSize(file)
	if err != nil {
		_ = file.Close()
		return nil, err
	}
	return &contentReference{file: file, capacity: capacity}, nil
}
func (o *object) retire() {
	o.mu.Lock()
	o.removed = true
	p := o.payload
	o.payload = nil
	o.mu.Unlock()
	if p != nil {
		p.release()
	}
}
func (o *object) persisted() {
	o.mu.Lock()
	p := o.payload
	o.payload = nil
	o.mu.Unlock()
	if p != nil {
		p.release()
	}
}

type shard struct {
	mu      sync.RWMutex
	objects map[Key]*object
}

func (p *shard) insert(o *object) {
	p.objects[o.key] = o
}
func (p *shard) remove(o *object) {
	if p.objects[o.key] != o {
		return
	}
	delete(p.objects, o.key)
}

type task struct {
	object *object
	remove bool
}
type Store struct {
	container, root                string
	db                             *sql.DB
	shards                         [16]shard
	tasks                          chan task
	reservedBytes, reservedObjects atomic.Int64
	ctx                            context.Context
	cancel                         context.CancelFunc
	done                           chan struct{}
	closeOnce                      sync.Once
	directoryMu                    sync.Mutex
	directory                      map[Key]uint64
	revision                       uint64
	available                      bool
	snapshot                       Ledger
	feeds                          map[*Feed]struct{}
}

// Open uses the existing rosetta.db with a sentry-owned connection.
func Open(dbPath, cacheRoot, container string) (*Store, error) {
	if dbPath == "" || cacheRoot == "" || container == "" {
		return nil, errors.New("cache: missing trusted initialization")
	}
	if err := os.MkdirAll(filepath.Dir(dbPath), 0700); err != nil {
		return nil, err
	}
	address := (&url.URL{Scheme: "file", Path: dbPath}).String() +
		"?_pragma=journal_mode(WAL)&_pragma=busy_timeout(50)&_pragma=synchronous(NORMAL)&_txlock=immediate"
	db, err := sql.Open("sqlite", address)
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	ctx, cancel := context.WithCancel(context.Background())
	s := &Store{container: container, root: filepath.Join(cacheRoot, "native-cache"), db: db,
		tasks: make(chan task, pendingObjects), ctx: ctx, cancel: cancel, done: make(chan struct{}),
		directory: make(map[Key]uint64), revision: 1, available: true, feeds: make(map[*Feed]struct{})}
	for i := range s.shards {
		s.shards[i].objects = make(map[Key]*object)
	}
	for _, statement := range []string{
		"CREATE TABLE IF NOT EXISTS native_cache_objects (container_id TEXT NOT NULL, group_key TEXT NOT NULL, object_key TEXT NOT NULL, relative_path TEXT NOT NULL, byte_size INTEGER NOT NULL CHECK(byte_size >= 0), last_access_ms INTEGER NOT NULL, PRIMARY KEY(container_id, group_key, object_key))",
		"CREATE INDEX IF NOT EXISTS native_cache_objects_lru ON native_cache_objects(container_id, last_access_ms)",
		"CREATE INDEX IF NOT EXISTS native_cache_objects_global_lru ON native_cache_objects(last_access_ms)",
	} {
		if _, err = db.ExecContext(ctx, statement); err != nil {
			cancel()
			_ = db.Close()
			return nil, err
		}
	}
	if err = s.recover(); err != nil {
		cancel()
		_ = db.Close()
		return nil, err
	}
	go s.run()
	return s, nil
}
func (s *Store) location(key Key) string {
	return filepath.Join(fmt.Sprintf("%x", sha256.Sum256([]byte(s.container))),
		fmt.Sprintf("%x", sha256.Sum256([]byte(key.Group))),
		fmt.Sprintf("%x.cache", sha256.Sum256([]byte(key.Key))))
}
func (s *Store) partition(key Key) *shard {
	fingerprint := sha256.Sum256([]byte(key.Group + "\x00" + key.Key))
	return &s.shards[fingerprint[0]&15]
}
func (s *Store) recover() error {
	rows, err := s.db.QueryContext(s.ctx, "SELECT group_key, object_key, relative_path, byte_size, last_access_ms FROM native_cache_objects WHERE container_id = ?", s.container)
	if err != nil {
		return err
	}
	defer func() { _ = rows.Close() }()
	for rows.Next() {
		o := new(object)
		var access int64
		if err := rows.Scan(&o.key.Group, &o.key.Key, &o.path, &o.length, &access); err != nil {
			return err
		}
		if o.path != s.location(o.key) {
			return errors.New("cache: inconsistent directory record")
		}
		o.access.Store(access)
		o.flushed.Store(access)
		s.partition(o.key).insert(o)
		s.directory[o.key] = o.length
	}
	return rows.Err()
}
func (s *Store) validKey(key Key) bool {
	return len(key.Group) > 0 && len(key.Group) <= 4096 && len(key.Key) > 0 && len(key.Key) <= 4096
}

// Store borrows an immutable file. Accepted ranges are immediately readable
// from its original FD; persistence never blocks the caller on disk or SQL.
func (s *Store) Store(entries []StorageEntry, file *os.File) ([]byte, error) {
	if len(entries) > MaximumEntries {
		return nil, errors.New("cache: too many publications")
	}
	result := make([]byte, len(entries))
	if len(entries) == 0 {
		return result, nil
	}
	if file == nil {
		return nil, unix.EBADF
	}
	capacity, err := fileSize(file)
	if err != nil {
		return nil, err
	}
	var total uint64
	for _, entry := range entries {
		if !s.validKey(Key{entry.Group, entry.Key}) || entry.Offset > capacity ||
			entry.Length > capacity-entry.Offset || entry.Length > MaximumBytes ||
			total > MaximumBytes-entry.Length {
			return nil, errors.New("cache: invalid publication range or batch")
		}
		total += entry.Length
	}
	fd, err := unix.FcntlInt(file.Fd(), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	p := &payload{file: os.NewFile(uintptr(fd), "cache-payload"), references: 1, capacity: capacity}
	defer p.release()
	for i, entry := range entries {
		key := Key{entry.Group, entry.Key}
		part := s.partition(key)
		part.mu.Lock()
		if s.ctx.Err() != nil {
			result[i] = statusUnavailable
			part.mu.Unlock()
			continue
		}
		if _, exists := part.objects[key]; exists {
			result[i] = statusNotApplied
			part.mu.Unlock()
			continue
		}
		if s.reservedObjects.Add(1) > pendingObjects {
			s.reservedObjects.Add(-1)
			result[i] = statusBusy
			part.mu.Unlock()
			continue
		}
		if s.reservedBytes.Add(int64(entry.Length)) > pendingBytes {
			s.reservedBytes.Add(-int64(entry.Length))
			s.reservedObjects.Add(-1)
			result[i] = statusBusy
			part.mu.Unlock()
			continue
		}
		p.acquire()
		o := &object{key: key, path: s.location(key), length: entry.Length, offset: entry.Offset, payload: p}
		o.access.Store(time.Now().UnixMilli())
		select {
		case s.tasks <- task{object: o}:
			part.insert(o)
			s.changed(o.key, o.length, true)
		default:
			o.retire()
			s.reservedObjects.Add(-1)
			s.reservedBytes.Add(-int64(entry.Length))
			result[i] = statusBusy
		}
		part.mu.Unlock()
	}
	return result, nil
}
func (s *Store) Load(queries []Query) (*LoadResult, error) {
	if len(queries) > MaximumEntries {
		return nil, errors.New("cache: too many queries")
	}
	for _, query := range queries {
		if !s.validKey(Key(query)) {
			return nil, errors.New("cache: invalid query")
		}
	}
	reply := &LoadResult{Results: make([]Result, len(queries)), Entries: []Entry{}, Files: []*os.File{}}
	var bytes uint64
	for i, query := range queries {
		if s.ctx.Err() != nil {
			reply.Results[i].Status = statusUnavailable
			continue
		}
		key := Key(query)
		part := s.partition(key)
		part.mu.RLock()
		o := part.objects[key]
		part.mu.RUnlock()
		reply.Results[i].Status = statusNotApplied
		if o == nil {
			continue
		}
		if len(reply.Entries) == MaximumEntries || o.length > MaximumBytes-bytes {
			reply.Results[i].Status = statusUnavailable
			continue
		}
		view, err := o.snapshot(s.root)
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				s.removeMissing(o)
			}
			continue
		}
		if view.offset > view.capacity || o.length > view.capacity-view.offset {
			view.close()
			s.removeMissing(o)
			continue
		}
		reply.Entries = append(reply.Entries, Entry{uint32(i), o.key.Group, o.key.Key,
			uint32(len(reply.Files)), view.offset, o.length})
		reply.Files = append(reply.Files, view.file)
		reply.references = append(reply.references, view)
		reply.Results[i] = Result{Status: statusOK, Count: 1}
		bytes += o.length
		o.access.Store(time.Now().UnixMilli())
	}
	return reply, nil
}
func (s *Store) Remove(keys []Key) ([]byte, error) {
	if len(keys) > MaximumEntries {
		return nil, errors.New("cache: too many removals")
	}
	for _, key := range keys {
		if !s.validKey(key) {
			return nil, errors.New("cache: invalid removal")
		}
	}
	result := make([]byte, len(keys))
	for i, key := range keys {
		part := s.partition(key)
		part.mu.Lock()
		if s.ctx.Err() != nil {
			result[i] = statusUnavailable
			part.mu.Unlock()
			continue
		}
		o := part.objects[key]
		if o == nil {
			result[i] = statusNotApplied
			part.mu.Unlock()
			continue
		}
		select {
		case s.tasks <- task{object: o, remove: true}:
			part.remove(o)
			s.changed(o.key, 0, false)
			o.retire()
		default:
			result[i] = statusBusy
		}
		part.mu.Unlock()
	}
	return result, nil
}
func (s *Store) materialize(o *object) error {
	view, err := o.snapshot(s.root)
	if err != nil {
		return err
	}
	defer view.close()
	target := filepath.Join(s.root, o.path)
	if err = os.MkdirAll(filepath.Dir(target), 0700); err != nil {
		return err
	}
	temp, err := os.CreateTemp(filepath.Dir(target), ".pending-")
	if err != nil {
		return err
	}
	defer func() { _ = os.Remove(temp.Name()) }()
	defer func() { _ = temp.Close() }()
	_, err = io.CopyN(temp, io.NewSectionReader(view.file, int64(view.offset), int64(o.length)), int64(o.length))
	if err != nil {
		return err
	}
	if err = temp.Chmod(0400); err != nil {
		return err
	}
	if s.ctx.Err() != nil {
		return s.ctx.Err()
	}
	// Closing the completed write is part of publishing; deferred close only handles cleanup.
	if err = temp.Close(); err != nil {
		return err
	}
	err = publishFile(temp.Name(), target)
	if errors.Is(err, os.ErrExist) {
		return nil
	}
	return err
}
func (s *Store) forget(o *object) {
	part := s.partition(o.key)
	part.mu.Lock()
	if part.objects[o.key] == o {
		part.remove(o)
		s.changed(o.key, 0, false)
	}
	part.mu.Unlock()
	o.retire()
}
func (s *Store) removeMissing(o *object) {
	part := s.partition(o.key)
	part.mu.Lock()
	defer part.mu.Unlock()
	if part.objects[o.key] != o || s.ctx.Err() != nil {
		return
	}
	select {
	case s.tasks <- task{object: o, remove: true}:
		part.remove(o)
		s.changed(o.key, 0, false)
		o.retire()
	default:
	}
}
func (s *Store) commit(batch []task) {
	for start := 0; start < len(batch); {
		end := start + 1
		for end < len(batch) && batch[end].remove == batch[start].remove {
			end++
		}
		s.commitBatch(batch[start:end])
		start = end
	}
}
func (s *Store) commitBatch(batch []task) {
	ready := []task{}
	for _, task := range batch {
		if task.remove {
			ready = append(ready, task)
			continue
		}
		if err := s.materialize(task.object); err == nil {
			ready = append(ready, task)
		} else {
			s.forget(task.object)
		}
	}
	// All file I/O is outside this short writer transaction.
	accesses := make(map[*object]int64, len(ready))
	for _, task := range ready {
		accesses[task.object] = task.object.access.Load()
	}
	err := s.record(ready, accesses)
	for retry := 0; err != nil && retry < 32 && s.ctx.Err() == nil; retry++ {
		var sqliteError interface{ Code() int }
		if !errors.As(err, &sqliteError) || (sqliteError.Code()&255 != 5 && sqliteError.Code()&255 != 6) {
			break
		}
		timer := time.NewTimer(4 * time.Millisecond)
		select {
		case <-timer.C:
		case <-s.ctx.Done():
			timer.Stop()
		}
		err = s.record(ready, accesses)
	}
	for _, task := range ready {
		o := task.object
		if err == nil {
			if task.remove {
				_ = os.Remove(filepath.Join(s.root, o.path))
			} else {
				o.flushed.Store(accesses[o])
				o.persisted()
			}
		} else if !task.remove {
			s.forget(o)
		}
	}
	for _, task := range batch {
		if !task.remove {
			s.reservedObjects.Add(-1)
			s.reservedBytes.Add(-int64(task.object.length))
		}
	}
}
func (s *Store) record(ready []task, accesses map[*object]int64) error {
	tx, err := s.db.BeginTx(s.ctx, nil)
	if err == nil {
		for _, task := range ready {
			o := task.object
			if task.remove {
				_, err = tx.ExecContext(s.ctx, "DELETE FROM native_cache_objects WHERE container_id=? AND group_key=? AND object_key=?", s.container, o.key.Group, o.key.Key)
			} else {
				_, err = tx.ExecContext(s.ctx, "INSERT INTO native_cache_objects (container_id,group_key,object_key,relative_path,byte_size,last_access_ms) VALUES(?,?,?,?,?,?) ON CONFLICT(container_id,group_key,object_key) DO NOTHING",
					s.container, o.key.Group, o.key.Key, o.path, o.length, accesses[o])
			}
			if err != nil {
				break
			}
		}
		if err == nil {
			err = tx.Commit()
		} else {
			_ = tx.Rollback()
		}
	}
	return err
}
func (s *Store) maintenance() {
	touches := []*object{}
	for i := range s.shards {
		part := &s.shards[i]
		part.mu.RLock()
		for _, o := range part.objects {
			if o.access.Load() > o.flushed.Load() {
				touches = append(touches, o)
			}
		}
		part.mu.RUnlock()
	}
	for start := 0; start < len(touches); start += MaximumEntries {
		end := min(start+MaximumEntries, len(touches))
		tx, err := s.db.BeginTx(s.ctx, nil)
		if err != nil {
			return
		}
		accesses := make([]int64, end-start)
		for i, o := range touches[start:end] {
			accesses[i] = o.access.Load()
			_, err = tx.ExecContext(s.ctx, "UPDATE native_cache_objects SET last_access_ms=MAX(last_access_ms,?) WHERE container_id=? AND group_key=? AND object_key=?", accesses[i], s.container, o.key.Group, o.key.Key)
			if err != nil {
				break
			}
		}
		if err == nil {
			err = tx.Commit()
		} else {
			_ = tx.Rollback()
		}
		if err != nil {
			return
		}
		for i, o := range touches[start:end] {
			o.flushed.Store(accesses[i])
		}
	}
	s.evict()
}
func (s *Store) evict() {
	var bytes, count int64
	if err := s.db.QueryRowContext(s.ctx, "SELECT COALESCE(SUM(byte_size),0), COUNT(*) FROM native_cache_objects").Scan(&bytes, &count); err != nil ||
		(bytes <= diskBytes && count <= diskObjects) {
		return
	}
	// BEGIN IMMEDIATE makes selection and deletion one claim across sentries.
	// Release the writer after at most one ordinary batch, before any file I/O.
	for {
		tx, err := s.db.BeginTx(s.ctx, nil)
		if err != nil {
			return
		}
		var bytes, count int64
		err = tx.QueryRowContext(s.ctx, "SELECT COALESCE(SUM(byte_size),0), COUNT(*) FROM native_cache_objects").Scan(&bytes, &count)
		if err != nil || (bytes <= diskBytes*4/5 && count <= diskObjects*4/5) {
			_ = tx.Rollback()
			return
		}
		type victim struct {
			container, path string
			key             Key
			size            int64
		}
		var victims []victim
		rows, err := tx.QueryContext(s.ctx, "SELECT container_id,group_key,object_key,relative_path,byte_size FROM native_cache_objects ORDER BY last_access_ms, rowid LIMIT ?", MaximumEntries)
		if err != nil {
			_ = tx.Rollback()
			return
		}
		for (bytes > diskBytes*4/5 || count > diskObjects*4/5) && rows.Next() {
			var v victim
			if err = rows.Scan(&v.container, &v.key.Group, &v.key.Key, &v.path, &v.size); err != nil {
				break
			}
			victims = append(victims, v)
			bytes -= v.size
			count--
		}
		if err == nil {
			err = rows.Err()
		}
		_ = rows.Close()
		if err == nil {
			for _, v := range victims {
				_, err = tx.ExecContext(s.ctx, "DELETE FROM native_cache_objects WHERE container_id=? AND group_key=? AND object_key=?", v.container, v.key.Group, v.key.Key)
				if err != nil {
					break
				}
			}
		}
		if err != nil {
			_ = tx.Rollback()
			return
		}
		if err = tx.Commit(); err != nil {
			return
		}
		for _, v := range victims {
			if v.container == s.container {
				part := s.partition(v.key)
				part.mu.RLock()
				o := part.objects[v.key]
				part.mu.RUnlock()
				if o != nil {
					s.forget(o)
				}
			}
			_ = os.Remove(filepath.Join(s.root, v.path))
		}
	}
}
func (s *Store) run() {
	defer close(s.done)
	s.cleanup()
	ticker := time.NewTicker(time.Second)
	defer ticker.Stop()
	for {
		select {
		case <-s.ctx.Done():
			return
		case <-ticker.C:
			s.maintenance()
		case first := <-s.tasks:
			batch := []task{first}
			bytes := first.object.length
			timer := time.NewTimer(4 * time.Millisecond)
		collect:
			for len(batch) < MaximumEntries && bytes < MaximumBytes {
				select {
				case next := <-s.tasks:
					if bytes+next.object.length > MaximumBytes {
						// Keep queue order, including Remove -> Store of the
						// same key, while limiting each physical write batch.
						s.commit(batch)
						batch = nil
						bytes = 0
					}
					batch = append(batch, next)
					bytes += next.object.length
				case <-timer.C:
					break collect
				case <-s.ctx.Done():
					timer.Stop()
					return
				}
			}
			timer.Stop()
			s.commit(batch)
		}
	}
}
func (s *Store) cleanup() {
	known := make(map[string]*object)
	for i := range s.shards {
		part := &s.shards[i]
		part.mu.RLock()
		for _, o := range part.objects {
			known[o.path] = o
		}
		part.mu.RUnlock()
	}
	partitionRoot := filepath.Join(s.root, fmt.Sprintf("%x", sha256.Sum256([]byte(s.container))))
	_ = filepath.WalkDir(partitionRoot, func(path string, entry fs.DirEntry, err error) error {
		if s.ctx.Err() != nil {
			return s.ctx.Err()
		}
		if err != nil || entry.IsDir() {
			return nil
		}
		relative, err := filepath.Rel(s.root, path)
		if err == nil && known[relative] == nil {
			_ = os.Remove(path)
		}
		return nil
	})
	for path, o := range known {
		o.mu.Lock()
		pending := o.payload != nil
		o.mu.Unlock()
		if pending {
			continue
		}
		info, err := os.Stat(filepath.Join(s.root, path))
		if err == nil && info.Size() == int64(o.length) {
			continue
		}
		if _, err := s.db.ExecContext(s.ctx,
			"DELETE FROM native_cache_objects WHERE container_id=? AND group_key=? AND object_key=?",
			s.container, o.key.Group, o.key.Key); err == nil {
			s.forget(o)
			_ = os.Remove(filepath.Join(s.root, path))
		}
	}
}
func (s *Store) Close() error {
	s.halt()
	return s.db.Close()
}
func (s *Store) halt() {
	s.closeOnce.Do(func() {
		s.cancel()
		s.directoryMu.Lock()
		s.available = false
		s.revision++
		for feed := range s.feeds {
			feed.notify()
		}
		s.directoryMu.Unlock()
		<-s.done
		for i := range s.shards {
			part := &s.shards[i]
			part.mu.Lock()
			for _, o := range part.objects {
				o.retire()
			}
			clear(part.objects)
			part.mu.Unlock()
		}
	})
}

// Purge is a trusted container-lifecycle operation. Its caller must first
// terminate every producer and keep the container ID reserved until it returns.
// It is deliberately absent from the executor D-Bus interface.
func (s *Store) Purge() error {
	s.halt()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	for {
		_, err := s.db.ExecContext(ctx, "DELETE FROM native_cache_objects WHERE container_id=?", s.container)
		if err == nil {
			break
		}
		var sqliteError interface{ Code() int }
		if !errors.As(err, &sqliteError) || (sqliteError.Code()&255 != 5 && sqliteError.Code()&255 != 6) {
			return err
		}
		timer := time.NewTimer(4 * time.Millisecond)
		select {
		case <-timer.C:
		case <-ctx.Done():
			timer.Stop()
			return ctx.Err()
		}
	}
	return os.RemoveAll(filepath.Join(s.root, fmt.Sprintf("%x", sha256.Sum256([]byte(s.container)))))
}

// Ledger captures a complete in-memory directory; it does no file or SQL I/O.
func (s *Store) Ledger() Ledger {
	s.directoryMu.Lock()
	defer s.directoryMu.Unlock()
	return s.ledger()
}
func (s *Store) ledger() Ledger {
	if s.snapshot.Revision == s.revision {
		return s.snapshot
	}
	entries := make([]DirectoryEntry, 0, len(s.directory))
	for key, length := range s.directory {
		entries = append(entries, DirectoryEntry{key.Group, key.Key, length})
	}
	s.snapshot = Ledger{s.revision, s.available, entries}
	return s.snapshot
}

// changed runs before releasing the object's shard lock. A captured directory
// can therefore be used immediately by Load, without seeing half an insertion.
func (s *Store) changed(key Key, length uint64, present bool) {
	s.directoryMu.Lock()
	defer s.directoryMu.Unlock()
	oldLength, existed := s.directory[key]
	if present {
		s.directory[key] = length
	} else {
		delete(s.directory, key)
	}
	s.revision++
	for feed := range s.feeds {
		change, tracked := feed.changes[key]
		if !tracked {
			change.before = directoryValue{oldLength, existed}
		}
		change.after = directoryValue{length, present}
		if change.before == change.after {
			delete(feed.changes, key)
		} else {
			feed.changes[key] = change
		}
		feed.notify()
	}
}
func (s *Store) NewFeed() *Feed {
	s.directoryMu.Lock()
	defer s.directoryMu.Unlock()
	feed := &Feed{store: s, wake: make(chan struct{}, 1), changes: make(map[Key]directoryChange)}
	s.feeds[feed] = struct{}{}
	return feed
}
