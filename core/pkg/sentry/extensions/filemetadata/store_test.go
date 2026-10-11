//go:build linux || android

package filemetadata

import (
	stdcontext "context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func TestIsolationPersistenceAndHostMetadata(t *testing.T) {
	file, err := os.Create(filepath.Join(t.TempDir(), "file"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	h := hostFixture{file}.source(t)
	var before unix.Stat_t
	if err := unix.Fstat(int(file.Fd()), &before); err != nil {
		t.Fatal(err)
	}
	dbFile := filepath.Join(t.TempDir(), "rosetta.db")
	s, err := Open(dbFile, "container-a", assets.New())
	if err != nil {
		t.Fatal(err)
	}
	initial, err := s.Metadata(h)
	if err != nil || initial.UID != 0 {
		t.Fatalf("initial: %+v, %v", initial, err)
	}
	changed, err := s.Update(h, Update{
		Mask:             MetadataUID | MetadataGID | MetadataMode,
		ExpectedRevision: initial.Revision,
		Metadata:         Metadata{UID: 1000, GID: 2000, Mode: 0o640},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := s.Update(h, Update{Mask: MetadataMode, ExpectedRevision: initial.Revision}); !errors.Is(err, unix.EAGAIN) {
		t.Fatalf("stale update: %v", err)
	}
	if err := s.Set(h, "user.private", "value", unix.XATTR_CREATE); err != nil {
		t.Fatal(err)
	}
	if err := s.Set(h, "user.private", "duplicate", unix.XATTR_CREATE); !errors.Is(err, unix.EEXIST) {
		t.Fatalf("CREATE: %v", err)
	}
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	s, err = Open(dbFile, "container-a", assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	actual, err := s.Metadata(h)
	if err != nil || actual.UID != changed.UID || actual.GID != changed.GID || actual.Mode != changed.Mode {
		t.Fatalf("persisted: %+v, %v", actual, err)
	}
	var value []byte
	if n, err := s.Get(h, "user.private", 100, func(n uint32) []byte { value = make([]byte, n); return value }); err != nil || n != 5 || string(value) != "value" {
		t.Fatalf("xattr: %q %d %v", value, n, err)
	}
	other, err := Open(dbFile, "container-b", assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = other.Close() }()
	if m, err := other.Metadata(h); err != nil || m.UID != 0 {
		t.Fatalf("other container: %+v %v", m, err)
	}
	if _, err := other.Get(h, "user.private", 0, nil); !errors.Is(err, unix.ENODATA) {
		t.Fatalf("attribute leaked: %v", err)
	}
	var after unix.Stat_t
	if err := unix.Fstat(int(file.Fd()), &after); err != nil {
		t.Fatal(err)
	}
	if before.Uid != after.Uid || before.Gid != after.Gid || before.Mode != after.Mode {
		t.Fatalf("host metadata changed: before=%+v after=%+v", before, after)
	}
	if _, err := unix.Fgetxattr(int(file.Fd()), "user.private", nil); err == nil {
		t.Fatal("guest xattr reached the host")
	}
}

func TestACLInheritanceChmodAndUnlink(t *testing.T) {
	root := t.TempDir()
	dir, err := os.Open(root)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = dir.Close() }()
	parent := hostFixture{dir}.source(t)
	s, err := Open(filepath.Join(t.TempDir(), "rosetta.db"), "acl-container", assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	mask := vfs.MayRead | vfs.MayWrite | vfs.MayExec
	acl := &vfs.PosixACL{UGOPerms: 0o770, Mask: &mask, Users: []vfs.ACLUser{{UID: auth.KUID(1234), Perms: vfs.MayRead | vfs.MayWrite}}}
	if _, err := s.Update(parent, Update{Mask: MetadataDefaultACL, Metadata: Metadata{DefaultACL: acl.Serialize(s.userNS)}}); err != nil {
		t.Fatal(err)
	}
	file, err := os.Create(filepath.Join(root, "child"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	h := hostFixture{file}.source(t)
	if err := s.created(parent, h, linux.ModeRegular|0o640, 42, 43); err != nil {
		t.Fatal(err)
	}
	m, err := s.Metadata(h)
	if err != nil || m.UID != 42 || m.GID != 43 || m.Mode != 0o640 || len(m.AccessACL) == 0 {
		t.Fatalf("inheritance: %+v %v", m, err)
	}
	if _, err := s.Update(h, Update{Mask: MetadataMode, Metadata: Metadata{Mode: 0o600}}); err != nil {
		t.Fatal(err)
	}
	m, err = s.Metadata(h)
	if err != nil {
		t.Fatal(err)
	}
	parsed, err := vfs.ParsePosixACL(m.AccessACL, s.userNS)
	if err != nil || parsed.Mask == nil || *parsed.Mask != 0 {
		t.Fatalf("chmod mask: %+v %v", parsed, err)
	}
	id, err := h.ID()
	if err != nil {
		t.Fatal(err)
	}
	s.Pin(id)
	defer s.Unpin(id)
	if err := s.Set(h, "user.retired", "old", 0); err != nil {
		t.Fatal(err)
	}
	if err := os.Remove(file.Name()); err != nil {
		t.Fatal(err)
	}
	s.Retire(id)
	if _, err := s.Metadata(h); err != nil {
		t.Fatalf("open unlinked inode lost metadata: %v", err)
	}
	if err := s.Set(h, "user.retired", "still-open", 0); err != nil {
		t.Fatal(err)
	}
	var rows int
	if err := s.db.QueryRow("SELECT COUNT(*) FROM file_inodes WHERE container_id=? AND host_dev=? AND host_ino=?", s.containerID, int64(id.Dev), int64(id.Ino)).Scan(&rows); err != nil || rows != 0 {
		t.Fatalf("retired inode persisted: %d %v", rows, err)
	}
}

func TestConcurrentAliasesAndMaximumXattr(t *testing.T) {
	file, err := os.Create(filepath.Join(t.TempDir(), "file"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	h := hostFixture{file}.source(t)
	s, err := Open(filepath.Join(t.TempDir(), "rosetta.db"), "concurrent", assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	if _, err := s.Metadata(h); err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	for i := 0; i < 16; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			for j := 0; j < 10; j++ {
				if _, err := s.Update(h, Update{Mask: MetadataUID, Metadata: Metadata{UID: uint32(i)}}); err != nil {
					t.Errorf("update: %v", err)
					return
				}
			}
		}(i)
	}
	wg.Wait()
	if m, err := s.Metadata(h); err != nil || m.Revision != 161 {
		t.Fatalf("lost update: %+v %v", m, err)
	}
	value := strings.Repeat("x", linux.XATTR_SIZE_MAX)
	if err := s.Set(h, "user.max", value, 0); err != nil {
		t.Fatal(err)
	}
	if n, err := s.Get(h, "user.max", 0, nil); err != nil || n != linux.XATTR_SIZE_MAX {
		t.Fatalf("maximum size: %d %v", n, err)
	}
	if _, err := s.Get(h, "user.max", 1, nil); !errors.Is(err, unix.ERANGE) {
		t.Fatalf("small buffer: %v", err)
	}
	if err := s.Remove(h, "user.missing"); !errors.Is(err, unix.ENODATA) {
		t.Fatalf("missing remove: %v", err)
	}
}

type hostFixture struct{ file *os.File }

func (f hostFixture) source(t *testing.T) HostFile {
	t.Helper()
	read := func() (linux.Statx, error) {
		var st unix.Stat_t
		if err := unix.Fstat(int(f.file.Fd()), &st); err != nil {
			return linux.Statx{}, err
		}
		return linux.Statx{Mask: linux.STATX_BASIC_STATS, UID: st.Uid, GID: st.Gid, Mode: uint16(st.Mode),
			Ino: st.Ino, DevMajor: unix.Major(st.Dev), DevMinor: unix.Minor(st.Dev), Nlink: uint32(st.Nlink),
			Ctime: linux.NsecToStatxTimestamp(st.Ctim.Nano())}, nil
	}
	st, err := read()
	if err != nil {
		t.Fatal(err)
	}
	return HostFile{Stat: st, Refresh: read}
}

func TestSharedViewAndDatabaseFailure(t *testing.T) {
	file, err := os.Create(filepath.Join(t.TempDir(), "file"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	source := hostFixture{file}.source(t)
	store, err := Open(filepath.Join(t.TempDir(), "rosetta.db"), "failure", assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = store.Close() }()
	ctx := context.Background()
	first, err := store.Bind(ctx, source.Stat, func(context.Context) (linux.Statx, error) { return source.Refresh() })
	if err != nil {
		t.Fatal(err)
	}
	defer first.Release()
	alias, err := store.Bind(ctx, source.Stat, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer alias.Release()
	if err := first.Apply(ctx, linux.Statx{Mask: linux.STATX_UID, UID: 42}, false); err != nil {
		t.Fatal(err)
	}
	view, err := alias.View()
	if err != nil || view.UID != 42 {
		t.Fatalf("shared snapshot: %+v %v", view, err)
	}
	if _, err := store.db.Exec("CREATE TRIGGER reject_metadata BEFORE UPDATE ON file_inodes BEGIN SELECT RAISE(FAIL, 'test failure'); END"); err != nil {
		t.Fatal(err)
	}
	// SQLite 错误会原样到达 guest 的 syscall 返回值;gVisor 只认 errno,
	// 其他错误类型会让 Sentry panic,所以必须换成 EIO。
	if err := first.Apply(ctx, linux.Statx{Mask: linux.STATX_UID, UID: 99}, false); !errors.Is(err, unix.EIO) {
		t.Fatalf("failed transaction: %T %v", err, err)
	}
	current, err := alias.View()
	if err != nil || current.UID != 42 || current.Revision != view.Revision {
		t.Fatalf("failed transaction published: %+v %v", current, err)
	}
	// A held database writer cannot delay the ordinary permission snapshot.
	conn, err := store.db.Conn(stdcontext.Background())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = conn.Close() }()
	if _, err := conn.ExecContext(stdcontext.Background(), "BEGIN IMMEDIATE"); err != nil {
		t.Fatal(err)
	}
	defer func() { _, _ = conn.ExecContext(stdcontext.Background(), "ROLLBACK") }()
	for range 10000 {
		if _, err := alias.View(); err != nil {
			t.Fatal(err)
		}
	}
}

func TestReadFailureReturnsErrno(t *testing.T) {
	file, err := os.Create(filepath.Join(t.TempDir(), "file"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	store, err := Open(filepath.Join(t.TempDir(), "rosetta.db"), "read-failure", assets.New())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = store.Close() }()
	if _, err := store.db.Exec("DROP TABLE file_xattrs"); err != nil {
		t.Fatal(err)
	}
	if _, err := store.Bind(context.Background(), hostFixture{file}.source(t).Stat, nil); !errors.Is(err, unix.EIO) {
		t.Fatalf("broken xattr table: %T %v", err, err)
	}
}
