//go:build linux || android

// Package filemetadata stores the guest view of host-backed inode metadata.
// Host data and host metadata are never copied into a writable replacement.
package filemetadata

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"log"
	"net/url"
	"os"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	gcontext "gvisor.dev/gvisor/pkg/context"
	gerrors "gvisor.dev/gvisor/pkg/errors"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	_ "modernc.org/sqlite"
)

// Metadata is one immutable virtual permission snapshot in the guest initial domain.
type Metadata struct {
	UID, GID, Mode        uint32
	CtimeNS               int64
	Revision              uint64
	Flags                 uint32
	AccessACL, DefaultACL []byte
}

type Update struct {
	Mask             uint32
	ExpectedRevision uint64
	Metadata
}

const MetadataHasCapability uint32 = 1
const (
	MetadataUID uint32 = 1 << iota
	MetadataGID
	MetadataMode
	MetadataAccessACL
	MetadataDefaultACL
	MetadataKillPriv
)

type HostFileID struct{ Dev, Ino uint64 }

// HostFile identifies an original Gofer inode from its existing stat reply.
// Refresh uses that same control FD only at metadata mutation boundaries.
type HostFile struct {
	Stat    linux.Statx
	Refresh func() (linux.Statx, error)
}

func (h HostFile) ID() (HostFileID, error) {
	if h.Stat.Mask&linux.STATX_INO == 0 {
		return HostFileID{}, unix.EIO
	}
	return HostFileID{Dev: unix.Mkdev(h.Stat.DevMajor, h.Stat.DevMinor), Ino: h.Stat.Ino}, nil
}

// Store belongs to the container's Sentry and serves all host-backed mounts.
// The registry lock protects references only; DB work holds an inode lock.
type Store struct {
	db          *sql.DB
	containerID string
	userNS      *auth.UserNamespace
	healthy     atomic.Bool
	mu          sync.Mutex
	entries     map[HostFileID]*inode
	clock       uint64
}

type inode struct {
	mu       sync.Mutex
	coord    sync.RWMutex
	view     atomic.Pointer[gofer.GuestMetadataView]
	fileType linux.FileMode
	loaded   bool
	retired  bool
	metadata Metadata
	xattrs   map[string]string
	// The following fields are protected by Store.mu.
	refs    int
	lastUse uint64
}

// Open uses the same empty-install schema as Room. No legacy table is read.
func Open(dbFile, containerID string) (*Store, error) {
	if containerID == "" {
		return nil, unix.EINVAL
	}
	u := url.URL{Scheme: "file", Path: dbFile}
	q := url.Values{}
	for _, pragma := range []string{"journal_mode(WAL)", "busy_timeout(5000)", "synchronous(NORMAL)", "foreign_keys(ON)"} {
		q.Add("_pragma", pragma)
	}
	u.RawQuery = q.Encode()
	db, err := sql.Open("sqlite", u.String())
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(4)
	for _, ddl := range []string{
		`CREATE TABLE IF NOT EXISTS file_inodes (
		container_id TEXT NOT NULL, host_dev INTEGER NOT NULL, host_ino INTEGER NOT NULL,
		uid INTEGER NOT NULL, gid INTEGER NOT NULL, mode INTEGER NOT NULL,
		access_acl BLOB, default_acl BLOB, metadata_ctime_ns INTEGER NOT NULL,
		revision INTEGER NOT NULL, PRIMARY KEY(container_id,host_dev,host_ino))`,
		`CREATE TABLE IF NOT EXISTS file_xattrs (
		container_id TEXT NOT NULL, host_dev INTEGER NOT NULL, host_ino INTEGER NOT NULL,
		name TEXT NOT NULL, value BLOB NOT NULL, PRIMARY KEY(container_id,host_dev,host_ino,name),
		FOREIGN KEY(container_id,host_dev,host_ino) REFERENCES
		file_inodes(container_id,host_dev,host_ino) ON DELETE CASCADE)`,
	} {
		if _, err := db.Exec(ddl); err != nil {
			_ = db.Close()
			return nil, fmt.Errorf("filemetadata: schema: %w", err)
		}
	}
	s := &Store{db: db, containerID: containerID, userNS: auth.NewRootUserNamespace(), entries: make(map[HostFileID]*inode)}
	s.healthy.Store(true)
	return s, nil
}

func (s *Store) Close() error {
	s.healthy.Store(false)
	return s.db.Close()
}

func (s *Store) entry(id HostFileID) *inode {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.clock++
	n := s.entries[id]
	if n == nil {
		n = &inode{}
		s.entries[id] = n
	}
	n.lastUse = s.clock
	n.refs++ // transient operation reference
	return n
}

func (s *Store) Pin(id HostFileID) {
	s.mu.Lock()
	defer s.mu.Unlock()
	n := s.entries[id]
	if n == nil {
		n = &inode{}
		s.entries[id] = n
	}
	n.refs++
}

func (s *Store) Unpin(id HostFileID) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if n := s.entries[id]; n != nil {
		if n.refs <= 0 {
			panic("filemetadata: unbalanced inode reference")
		}
		n.refs--
	}
	// Active control FDs retain their state. Cold, unreferenced snapshots are
	// bounded; no persistent SQL lookup is added to read/write/mmap.
	for len(s.entries) > 512 {
		var oldest *inode
		var victim HostFileID
		for key, n := range s.entries {
			if n.refs == 0 && (oldest == nil || n.lastUse < oldest.lastUse) {
				oldest, victim = n, key
			}
		}
		if oldest == nil {
			break
		}
		delete(s.entries, victim)
	}
}

func (s *Store) withWrite(action func(context.Context, *sql.Conn) error) error {
	ctx := context.Background()
	conn, err := s.db.Conn(ctx)
	if err != nil {
		return unix.EIO
	}
	defer func() { _ = conn.Close() }()
	if _, err := conn.ExecContext(ctx, "BEGIN IMMEDIATE"); err != nil {
		return fmt.Errorf("filemetadata: begin: %w", err)
	}
	defer func() { _, _ = conn.ExecContext(ctx, "ROLLBACK") }()
	if err := action(ctx, conn); err != nil {
		return err
	}
	_, err = conn.ExecContext(ctx, "COMMIT")
	return err
}

func (s *Store) read(id HostFileID, n *inode) error {
	m := &n.metadata
	err := s.db.QueryRow(`SELECT uid,gid,mode,access_acl,default_acl,metadata_ctime_ns,revision
		FROM file_inodes WHERE container_id=? AND host_dev=? AND host_ino=?`,
		s.containerID, int64(id.Dev), int64(id.Ino)).Scan(
		&m.UID, &m.GID, &m.Mode, &m.AccessACL, &m.DefaultACL, &m.CtimeNS, &m.Revision)
	if err != nil {
		return err
	}
	rows, err := s.db.Query(`SELECT name,value FROM file_xattrs
		WHERE container_id=? AND host_dev=? AND host_ino=?`, s.containerID, int64(id.Dev), int64(id.Ino))
	if err != nil {
		return err
	}
	defer func() { _ = rows.Close() }()
	n.xattrs = make(map[string]string)
	for rows.Next() {
		var name string
		var value []byte
		if err := rows.Scan(&name, &value); err != nil {
			return err
		}
		n.xattrs[name] = string(value)
	}
	if err := rows.Err(); err != nil {
		return err
	}
	if _, ok := n.xattrs[linux.XATTR_SECURITY_CAPABILITY]; ok {
		m.Flags |= MetadataHasCapability
	}
	if err := s.publish(n, n.metadata); err != nil {
		return err
	}
	n.loaded = true
	return nil
}

func (s *Store) persist(ctx context.Context, conn *sql.Conn, id HostFileID, m Metadata) error {
	_, err := conn.ExecContext(ctx, `INSERT INTO file_inodes
		(container_id,host_dev,host_ino,uid,gid,mode,access_acl,default_acl,metadata_ctime_ns,revision)
		VALUES(?,?,?,?,?,?,?,?,?,?) ON CONFLICT(container_id,host_dev,host_ino) DO UPDATE SET
		uid=excluded.uid,gid=excluded.gid,mode=excluded.mode,access_acl=excluded.access_acl,
		default_acl=excluded.default_acl,metadata_ctime_ns=excluded.metadata_ctime_ns,revision=excluded.revision`,
		s.containerID, int64(id.Dev), int64(id.Ino), m.UID, m.GID, m.Mode,
		m.AccessACL, m.DefaultACL, m.CtimeNS, m.Revision)
	return err
}

func (s *Store) load(h HostFile) (HostFileID, *inode, error) {
	if !s.healthy.Load() {
		return HostFileID{}, nil, unix.EIO
	}
	st := h.Stat
	id, err := h.ID()
	if err != nil {
		return HostFileID{}, nil, err
	}
	n := s.entry(id)
	loaded := false
	defer func() {
		if !loaded {
			s.Unpin(id)
		}
	}()
	n.mu.Lock()
	defer n.mu.Unlock()
	n.fileType = linux.FileMode(st.Mode).FileType()
	if n.loaded {
		loaded = true
		return id, n, nil
	}
	if err := s.read(id, n); !errors.Is(err, sql.ErrNoRows) {
		loaded = err == nil
		return id, n, err
	}
	if st.Nlink == 0 {
		// A missing retired node must never silently reappear in the DB.
		return id, nil, unix.ESTALE
	}
	m := Metadata{UID: 65534, GID: 65534, Mode: uint32(st.Mode) & 0o7777, CtimeNS: st.Ctime.ToNsec(), Revision: 1}
	if st.UID == uint32(os.Geteuid()) {
		m.UID = 0
	}
	if st.GID == uint32(os.Getegid()) {
		m.GID = 0
	}
	if err := s.withWrite(func(ctx context.Context, conn *sql.Conn) error {
		_, err := conn.ExecContext(ctx, `INSERT OR IGNORE INTO file_inodes
			(container_id,host_dev,host_ino,uid,gid,mode,metadata_ctime_ns,revision)
			VALUES(?,?,?,?,?,?,?,?)`, s.containerID, int64(id.Dev), int64(id.Ino), m.UID, m.GID, m.Mode, m.CtimeNS, m.Revision)
		return err
	}); err != nil {
		return id, nil, err
	}
	err = s.read(id, n)
	loaded = err == nil
	return id, n, err
}

func (s *Store) Metadata(h HostFile) (Metadata, error) {
	id, n, err := s.load(h)
	if err != nil {
		return Metadata{}, err
	}
	defer s.Unpin(id)
	n.mu.Lock()
	defer n.mu.Unlock()
	return n.metadata, nil
}

// manageable is a side-effect-free bound, not an emulation of every LSM or
// remote filesystem policy. It does not gate already-authorized data writes.
func (s *Store) manageable(h HostFile) error {
	st := h.Stat
	if h.Refresh != nil {
		var err error
		st, err = h.Refresh()
		if err != nil {
			return err
		}
		id, err := (HostFile{Stat: st}).ID()
		if err != nil {
			return err
		}
		original, _ := h.ID()
		if id != original {
			return unix.ESTALE
		}
	}
	if st.Mask&linux.STATX_UID == 0 || st.UID != uint32(os.Geteuid()) {
		return unix.EPERM
	}
	if st.Attributes&st.AttributesMask&(linux.STATX_ATTR_IMMUTABLE|linux.STATX_ATTR_APPEND) != 0 {
		return unix.EPERM
	}
	return nil
}

func (s *Store) Update(h HostFile, change Update) (Metadata, error) {
	id, n, err := s.load(h)
	if err != nil {
		return Metadata{}, err
	}
	defer s.Unpin(id)
	n.mu.Lock()
	defer n.mu.Unlock()
	removal := change.Mask&MetadataKillPriv != 0 &&
		change.Mask&^(MetadataKillPriv|MetadataMode) == 0 && change.Mode&^n.metadata.Mode == 0
	if !removal {
		if err := s.manageable(h); err != nil {
			return Metadata{}, err
		}
	}
	return s.updateLocked(id, n, change)
}

func (s *Store) updateLocked(id HostFileID, n *inode, change Update) (Metadata, error) {
	if change.Mask & ^uint32(MetadataUID|MetadataGID|MetadataMode|MetadataAccessACL|MetadataDefaultACL|MetadataKillPriv) != 0 {
		return Metadata{}, unix.EINVAL
	}
	if change.ExpectedRevision != 0 && change.ExpectedRevision != n.metadata.Revision {
		return Metadata{}, unix.EAGAIN
	}
	m := n.metadata
	if change.Mask&MetadataUID != 0 {
		if change.UID == ^uint32(0) {
			return Metadata{}, unix.EINVAL
		}
		m.UID = change.UID
	}
	if change.Mask&MetadataGID != 0 {
		if change.GID == ^uint32(0) {
			return Metadata{}, unix.EINVAL
		}
		m.GID = change.GID
	}
	if change.Mask&MetadataMode != 0 {
		m.Mode = change.Mode & 0o7777
	}
	if change.Mask&MetadataAccessACL != 0 {
		m.AccessACL = append([]byte(nil), change.AccessACL...)
	}
	if change.Mask&MetadataDefaultACL != 0 {
		m.DefaultACL = append([]byte(nil), change.DefaultACL...)
	}
	if change.Mask&MetadataMode != 0 && change.Mask&MetadataAccessACL == 0 && len(m.AccessACL) != 0 {
		acl, err := vfs.ParsePosixACL(m.AccessACL, s.userNS)
		if err != nil {
			return Metadata{}, err
		}
		if acl != nil {
			updated := acl.Chmod(uint16(m.Mode))
			m.AccessACL = updated.Serialize(s.userNS)
		}
	}
	for _, value := range [][]byte{m.AccessACL, m.DefaultACL} {
		if len(value) > linux.XATTR_SIZE_MAX {
			return Metadata{}, unix.E2BIG
		}
		if _, err := vfs.ParsePosixACL(value, s.userNS); err != nil {
			return Metadata{}, err
		}
	}
	if len(m.AccessACL) != 0 {
		acl, err := vfs.ParsePosixACL(m.AccessACL, s.userNS)
		if err != nil {
			return Metadata{}, err
		}
		if acl != nil {
			perms, equivalent := acl.Mode()
			m.Mode = (m.Mode & ^uint32(0o777)) | uint32(perms)
			if equivalent {
				m.AccessACL = nil
			}
		}
	}
	m.CtimeNS, m.Revision = time.Now().UnixNano(), m.Revision+1
	if !n.retired {
		if err := s.withWrite(func(ctx context.Context, conn *sql.Conn) error {
			if err := s.persist(ctx, conn, id, m); err != nil {
				return err
			}
			if change.Mask&MetadataKillPriv != 0 {
				_, err := conn.ExecContext(ctx, `DELETE FROM file_xattrs WHERE container_id=? AND host_dev=? AND host_ino=? AND name=?`,
					s.containerID, int64(id.Dev), int64(id.Ino), linux.XATTR_SECURITY_CAPABILITY)
				return err
			}
			return nil
		}); err != nil {
			return Metadata{}, err
		}
	}
	n.metadata = m
	if change.Mask&MetadataKillPriv != 0 {
		delete(n.xattrs, linux.XATTR_SECURITY_CAPABILITY)
		m.Flags &^= MetadataHasCapability
		n.metadata.Flags = m.Flags
	}
	if err := s.publish(n, n.metadata); err != nil {
		return Metadata{}, err
	}
	return m, nil
}

func (s *Store) created(parent, child HostFile, mode linux.FileMode, uid auth.KUID, gid auth.KGID) error {
	parentMetadata, err := s.Metadata(parent)
	if err != nil {
		return err
	}
	id, err := child.ID()
	if err != nil {
		return err
	}
	n := s.entry(id)
	defer s.Unpin(id)
	n.mu.Lock()
	defer n.mu.Unlock()
	m := Metadata{UID: uint32(uid), GID: uint32(gid), Mode: uint32(mode & 0o7777), CtimeNS: time.Now().UnixNano(), Revision: 1}
	if mode.FileType() != linux.ModeSymlink && len(parentMetadata.DefaultACL) != 0 {
		acl, err := vfs.ParsePosixACL(parentMetadata.DefaultACL, s.userNS)
		if err != nil {
			return err
		}
		if acl != nil {
			access := acl.MaskNewFileMode(uint16(m.Mode))
			perms, equivalent := access.Mode()
			m.Mode = (m.Mode & ^uint32(0o777)) | uint32(perms)
			if !equivalent {
				m.AccessACL = access.Serialize(s.userNS)
			}
			if mode.IsDir() {
				m.DefaultACL = append([]byte(nil), parentMetadata.DefaultACL...)
			}
		}
	}
	if err := s.withWrite(func(ctx context.Context, conn *sql.Conn) error {
		// An explicit successful O_EXCL/mkdir operation establishes a new
		// inode generation, so stale attributes are discarded atomically.
		if _, err := conn.ExecContext(ctx, `DELETE FROM file_inodes WHERE container_id=? AND host_dev=? AND host_ino=?`, s.containerID, int64(id.Dev), int64(id.Ino)); err != nil {
			return err
		}
		return s.persist(ctx, conn, id, m)
	}); err != nil {
		return err
	}
	n.fileType = mode.FileType()
	n.metadata, n.xattrs, n.loaded, n.retired = m, make(map[string]string), true, false
	return s.publish(n, m)
}

func (s *Store) supported(name string) bool {
	return strings.HasPrefix(name, "user.") || strings.HasPrefix(name, "trusted.") || name == linux.XATTR_SECURITY_CAPABILITY
}

func (s *Store) Get(h HostFile, name string, size uint32, getValueBuf func(uint32) []byte) (uint32, error) {
	if !s.supported(name) {
		return 0, unix.EOPNOTSUPP
	}
	id, n, err := s.load(h)
	if err != nil {
		return 0, err
	}
	defer s.Unpin(id)
	n.mu.Lock()
	defer n.mu.Unlock()
	value, ok := n.xattrs[name]
	if !ok {
		return 0, unix.ENODATA
	}
	length := uint32(len(value))
	if size != 0 && size < length {
		return 0, unix.ERANGE
	}
	if getValueBuf != nil {
		copy(getValueBuf(length), value)
	}
	return length, nil
}

func (s *Store) Set(h HostFile, name, value string, flags uint32) error {
	if !s.supported(name) {
		return unix.EOPNOTSUPP
	}
	if flags & ^uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) != 0 {
		return unix.EINVAL
	}
	if len(value) > linux.XATTR_SIZE_MAX {
		return unix.E2BIG
	}
	if len(name) == 0 || len(name) > linux.XATTR_NAME_MAX || strings.IndexByte(name, 0) >= 0 {
		return unix.ERANGE
	}
	if err := s.manageable(h); err != nil {
		return err
	}
	id, n, err := s.load(h)
	if err != nil {
		return err
	}
	defer s.Unpin(id)
	n.mu.Lock()
	defer n.mu.Unlock()
	_, present := n.xattrs[name]
	if flags&unix.XATTR_CREATE != 0 && present {
		return unix.EEXIST
	}
	if flags&unix.XATTR_REPLACE != 0 && !present {
		return unix.ENODATA
	}
	m := n.metadata
	m.CtimeNS, m.Revision = time.Now().UnixNano(), m.Revision+1
	if !n.retired {
		if err := s.withWrite(func(ctx context.Context, conn *sql.Conn) error {
			if err := s.persist(ctx, conn, id, m); err != nil {
				return err
			}
			_, err := conn.ExecContext(ctx, `INSERT INTO file_xattrs(container_id,host_dev,host_ino,name,value)
				VALUES(?,?,?,?,?) ON CONFLICT(container_id,host_dev,host_ino,name) DO UPDATE SET value=excluded.value`,
				s.containerID, int64(id.Dev), int64(id.Ino), name, []byte(value))
			return err
		}); err != nil {
			return err
		}
	}
	if name == linux.XATTR_SECURITY_CAPABILITY {
		m.Flags |= MetadataHasCapability
	}
	n.metadata = m
	n.xattrs[name] = value
	return s.publish(n, m)
}

func (s *Store) List(h HostFile, size uint64) ([]string, error) {
	id, n, err := s.load(h)
	if err != nil {
		return nil, err
	}
	defer s.Unpin(id)
	n.mu.Lock()
	defer n.mu.Unlock()
	names := make([]string, 0, len(n.xattrs)+2)
	for name := range n.xattrs {
		names = append(names, name)
	}
	if len(n.metadata.AccessACL) != 0 {
		names = append(names, linux.XATTR_NAME_POSIX_ACL_ACCESS)
	}
	if len(n.metadata.DefaultACL) != 0 {
		names = append(names, linux.XATTR_NAME_POSIX_ACL_DEFAULT)
	}
	sort.Strings(names)
	var length uint64
	for _, name := range names {
		length += uint64(len(name) + 1)
	}
	if length > linux.XATTR_LIST_MAX || size != 0 && length > size {
		return nil, unix.ERANGE
	}
	return names, nil
}

func (s *Store) Remove(h HostFile, name string) error {
	if !s.supported(name) {
		return unix.EOPNOTSUPP
	}
	if err := s.manageable(h); err != nil {
		return err
	}
	id, n, err := s.load(h)
	if err != nil {
		return err
	}
	defer s.Unpin(id)
	n.mu.Lock()
	defer n.mu.Unlock()
	if _, ok := n.xattrs[name]; !ok {
		return unix.ENODATA
	}
	m := n.metadata
	m.CtimeNS, m.Revision = time.Now().UnixNano(), m.Revision+1
	if !n.retired {
		if err := s.withWrite(func(ctx context.Context, conn *sql.Conn) error {
			if err := s.persist(ctx, conn, id, m); err != nil {
				return err
			}
			_, err := conn.ExecContext(ctx, `DELETE FROM file_xattrs WHERE container_id=? AND host_dev=? AND host_ino=? AND name=?`,
				s.containerID, int64(id.Dev), int64(id.Ino), name)
			return err
		}); err != nil {
			return err
		}
	}
	if name == linux.XATTR_SECURITY_CAPABILITY {
		m.Flags &^= MetadataHasCapability
	}
	n.metadata = m
	delete(n.xattrs, name)
	return s.publish(n, m)
}

func (s *Store) Retire(id HostFileID) {
	n := s.entry(id)
	defer s.Unpin(id)
	n.mu.Lock()
	defer n.mu.Unlock()
	if _, err := s.db.Exec(`DELETE FROM file_inodes WHERE container_id=? AND host_dev=? AND host_ino=?`,
		s.containerID, int64(id.Dev), int64(id.Ino)); err != nil {
		s.healthy.Store(false)
		log.Printf("filemetadata: inode retirement failed; metadata service fails closed: %v", err)
	}
	n.retired = true
}

// publish replaces one immutable view after the transaction has committed.
// Permission and ordinary I/O paths only load this pointer.
func (s *Store) publish(n *inode, m Metadata) error {
	access, err := vfs.ParsePosixACL(m.AccessACL, s.userNS)
	if err != nil {
		return err
	}
	defaults, err := vfs.ParsePosixACL(m.DefaultACL, s.userNS)
	if err != nil {
		return err
	}
	n.view.Store(&gofer.GuestMetadataView{UID: m.UID, GID: m.GID, Mode: n.fileType | linux.FileMode(m.Mode),
		CtimeNS: m.CtimeNS, Revision: m.Revision, AccessACL: access, DefaultACL: defaults,
		HasCapability: m.Flags&MetadataHasCapability != 0})
	return nil
}

var _ gofer.GuestMetadataProvider = (*Store)(nil)

// errno converts an error for the gofer hooks. Their results become guest
// syscall returns, and gVisor panics on error types it cannot map to an errno
// (for example *sqlite.Error or a fmt-wrapped errno). Storage failures fail
// closed as EIO; they never fall back to host metadata.
func errno(err error) error {
	if err == nil {
		return nil
	}
	var host unix.Errno
	if errors.As(err, &host) {
		return host
	}
	var guest *gerrors.Error
	if errors.As(err, &guest) {
		return guest
	}
	log.Printf("filemetadata: storage error reported as EIO: %v", err)
	return unix.EIO
}

func (s *Store) HostOwner() (auth.KUID, auth.KGID) {
	return auth.KUID(os.Geteuid()), auth.KGID(os.Getegid())
}

func (s *Store) Bind(ctx gcontext.Context, stat linux.Statx, refresh func(gcontext.Context) (linux.Statx, error)) (gofer.GuestMetadata, error) {
	id, n, err := s.load(HostFile{Stat: stat})
	if err != nil {
		return nil, errno(err)
	}
	return &handle{store: s, id: id, node: n, stat: stat, refresh: refresh}, nil
}

func (s *Store) Created(ctx gcontext.Context, parent gofer.GuestMetadata, stat linux.Statx, mode linux.FileMode, uid auth.KUID, gid auth.KGID) error {
	h, ok := parent.(*handle)
	if !ok || h.store != s {
		return unix.EINVAL
	}
	return errno(s.created(HostFile{Stat: h.stat}, HostFile{Stat: stat}, mode, uid, gid))
}

func (s *Store) DiscardCreated(stat linux.Statx) {
	id, err := (HostFile{Stat: stat}).ID()
	if err == nil {
		s.Retire(id)
	}
}

type handle struct {
	store   *Store
	id      HostFileID
	node    *inode
	stat    linux.Statx
	refresh func(gcontext.Context) (linux.Statx, error)
}

func (h *handle) file(ctx gcontext.Context) HostFile {
	f := HostFile{Stat: h.stat}
	if h.refresh != nil {
		f.Refresh = func() (linux.Statx, error) { return h.refresh(ctx) }
	}
	return f
}

func (h *handle) View() (*gofer.GuestMetadataView, error) {
	if !h.store.healthy.Load() {
		return nil, unix.EIO
	}
	return h.node.view.Load(), nil
}

func (h *handle) Apply(ctx gcontext.Context, stat linux.Statx, clearPrivs bool) error {
	change := Update{}
	if stat.Mask&linux.STATX_MODE != 0 {
		change.Mask |= MetadataMode
		change.Mode = uint32(stat.Mode)
	}
	if stat.Mask&linux.STATX_UID != 0 {
		change.Mask |= MetadataUID
		change.UID = stat.UID
	}
	if stat.Mask&linux.STATX_GID != 0 {
		change.Mask |= MetadataGID
		change.GID = stat.GID
	}
	if clearPrivs {
		view, err := h.View()
		if err != nil {
			return err
		}
		if view.HasCapability {
			change.Mask |= MetadataKillPriv
		}
	}
	if change.Mask == 0 {
		return nil
	}
	_, err := h.store.Update(h.file(ctx), change)
	return errno(err)
}

func (h *handle) checkXattr(creds *auth.Credentials, name string, access vfs.AccessTypes) (*gofer.GuestMetadataView, error) {
	view, err := h.View()
	if err != nil {
		return nil, err
	}
	if err := vfs.GenericCheckPermissions(creds, access, view.Mode, view.AccessACL, auth.KUID(view.UID), auth.KGID(view.GID)); err != nil {
		return nil, err
	}
	if err := vfs.CheckXattrPermissions(creds, access, view.Mode, auth.KUID(view.UID), name); err != nil {
		return nil, err
	}
	return view, nil
}

func (h *handle) GetXattr(ctx gcontext.Context, creds *auth.Credentials, opts *vfs.GetXattrOptions) (string, error) {
	view, err := h.View()
	if err != nil {
		return "", err
	}
	if strings.HasPrefix(opts.Name, linux.XATTR_SYSTEM_PREFIX) {
		return vfs.ACLGetXattr(creds, opts, view.Mode, view.AccessACL, view.DefaultACL)
	}
	if _, err := h.checkXattr(creds, opts.Name, vfs.MayRead); err != nil {
		return "", err
	}
	var data []byte
	_, err = h.store.Get(HostFile{Stat: h.stat}, opts.Name, 0, func(n uint32) []byte { data = make([]byte, n); return data })
	if err != nil {
		return "", errno(err)
	}
	value := string(data)
	if opts.Name == linux.XATTR_SECURITY_CAPABILITY {
		value, err = auth.FixupVfsCapDataOnGet(creds, value)
		if err != nil {
			return "", err
		}
	}
	if opts.Size != 0 && uint64(len(value)) > opts.Size {
		return "", unix.ERANGE
	}
	return value, nil
}

func (h *handle) SetXattr(ctx gcontext.Context, creds *auth.Credentials, opts *vfs.SetXattrOptions) error {
	view, err := h.View()
	if err != nil {
		return err
	}
	if strings.HasPrefix(opts.Name, linux.XATTR_SYSTEM_PREFIX) {
		acl, kind, err := vfs.ACLSetXattr(creds, opts, view.Mode, auth.KUID(view.UID))
		if err != nil {
			return err
		}
		_, _, err = h.SetACL(ctx, creds, kind, acl, true)
		return err
	}
	if _, err := h.checkXattr(creds, opts.Name, vfs.MayWrite); err != nil {
		return err
	}
	value := opts.Value
	if opts.Name == linux.XATTR_SECURITY_CAPABILITY {
		value, err = auth.FixupVfsCapDataOnSet(creds, value, auth.KUID(view.UID), auth.KGID(view.GID))
		if err != nil {
			return err
		}
	}
	return errno(h.store.Set(h.file(ctx), opts.Name, value, opts.Flags))
}

func (h *handle) ListXattr(creds *auth.Credentials, size uint64) ([]string, error) {
	names, err := h.store.List(HostFile{Stat: h.stat}, 0)
	if err != nil {
		return nil, errno(err)
	}
	kept := names[:0]
	var length uint64
	for _, name := range names {
		if strings.HasPrefix(name, linux.XATTR_TRUSTED_PREFIX) && !creds.HasRootCapability(linux.CAP_SYS_ADMIN) {
			continue
		}
		kept = append(kept, name)
		length += uint64(len(name) + 1)
	}
	if size != 0 && length > size {
		return nil, unix.ERANGE
	}
	return kept, nil
}

func (h *handle) RemoveXattr(ctx gcontext.Context, creds *auth.Credentials, name string) error {
	view, err := h.View()
	if err != nil {
		return err
	}
	if strings.HasPrefix(name, linux.XATTR_SYSTEM_PREFIX) {
		kind, err := vfs.ACLRemoveXattr(creds, name, view.Mode, auth.KUID(view.UID))
		if err != nil {
			return err
		}
		_, _, err = h.SetACL(ctx, creds, kind, nil, true)
		return err
	}
	if _, err := h.checkXattr(creds, name, vfs.MayWrite); err != nil {
		return err
	}
	return errno(h.store.Remove(h.file(ctx), name))
}

func (h *handle) SetACL(ctx gcontext.Context, creds *auth.Credentials, kind vfs.ACLType, acl *vfs.PosixACL, clearSGID bool) (*vfs.PosixACL, linux.FileMode, error) {
	view, err := h.View()
	if err != nil {
		return nil, 0, err
	}
	if view.Mode.FileType() == linux.ModeSymlink {
		return nil, 0, unix.EOPNOTSUPP
	}
	if !vfs.CanActAsOwner(creds, auth.KUID(view.UID)) {
		return nil, 0, unix.EPERM
	}
	change := Update{}
	switch kind {
	case vfs.AccessACL:
		change.Mask = MetadataAccessACL | MetadataMode
		change.Mode = uint32(view.Mode)
		if acl != nil {
			mode, _ := acl.Mode()
			change.Mode = (change.Mode &^ 0o777) | uint32(mode)
			change.AccessACL = acl.Serialize(h.store.userNS)
		}
		if clearSGID && vfs.ShouldClearSGID(creds, linux.FileMode(change.Mode), auth.KUID(view.UID), auth.KGID(view.GID)) {
			change.Mode &^= linux.S_ISGID
		}
	case vfs.DefaultACL:
		if !view.Mode.IsDir() {
			if acl != nil {
				return nil, 0, unix.EACCES
			}
			return nil, view.Mode, nil
		}
		change.Mask = MetadataDefaultACL
		if acl != nil {
			change.DefaultACL = acl.Serialize(h.store.userNS)
		}
	default:
		return nil, 0, unix.EINVAL
	}
	m, err := h.store.Update(h.file(ctx), change)
	if err != nil {
		return nil, 0, errno(err)
	}
	result, err := h.View()
	if err != nil {
		return nil, 0, err
	}
	if kind == vfs.DefaultACL {
		return result.DefaultACL, linux.FileMode(m.Mode) | view.Mode.FileType(), nil
	}
	return result.AccessACL, linux.FileMode(m.Mode) | view.Mode.FileType(), nil
}

func (h *handle) DropPrivs(ctx gcontext.Context, mode uint32) error {
	_, err := h.store.Update(h.file(ctx), Update{Mask: MetadataKillPriv | MetadataMode, Metadata: Metadata{Mode: mode & 0o7777}})
	return errno(err)
}

func (h *handle) Coordinate(write bool) func() {
	if write {
		h.node.coord.Lock()
		return h.node.coord.Unlock
	}
	h.node.coord.RLock()
	return h.node.coord.RUnlock
}
func (h *handle) Retire() {
	if h.refresh != nil {
		stat, err := h.refresh(gcontext.Background())
		if err != nil {
			h.store.healthy.Store(false)
			return
		}
		if !linux.FileMode(stat.Mode).IsDir() && stat.Nlink != 0 {
			return
		}
	}
	h.store.Retire(h.id)
}
func (h *handle) Release() { h.store.Unpin(h.id) }
