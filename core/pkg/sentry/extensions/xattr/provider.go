//go:build linux || android

// Package xattr supplies an application-owned xattr overlay for a gofer root.
// The guest sees the host's existing attributes plus its own managed writes.
package xattr

import (
	"bytes"
	"context"
	"database/sql"
	"errors"
	"fmt"
	"log"
	"net/url"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync/atomic"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/runsc/fsgofer"
	_ "modernc.org/sqlite"
)

const databaseName = "rosetta-xattr.db"

// Provider is scoped to one rootfs and can be shared by its gofer connections.
// All writes use SQLite's cross-process transaction lock.
type Provider struct {
	db      *sql.DB
	rootKey string
	healthy atomic.Bool
}

var _ fsgofer.XattrProvider = (*Provider)(nil)

func Open(stateDir, rootPath string) (*Provider, error) {
	root, err := filepath.EvalSymlinks(rootPath)
	if err != nil {
		return nil, fmt.Errorf("解析 rootfs: %w", err)
	}
	root, err = filepath.Abs(root)
	if err != nil {
		return nil, err
	}
	var st unix.Stat_t
	if err := unix.Stat(root, &st); err != nil {
		return nil, fmt.Errorf("读取 rootfs 身份: %w", err)
	}
	if st.Mode&unix.S_IFMT != unix.S_IFDIR {
		return nil, unix.ENOTDIR
	}
	if err := os.MkdirAll(stateDir, 0o700); err != nil {
		return nil, fmt.Errorf("创建 xattr 状态目录: %w", err)
	}
	u := url.URL{Scheme: "file", Path: filepath.Join(stateDir, databaseName)}
	q := url.Values{}
	q.Add("_pragma", "journal_mode(WAL)")
	q.Add("_pragma", "busy_timeout(5000)")
	q.Add("_pragma", "synchronous(NORMAL)")
	u.RawQuery = q.Encode()
	db, err := sql.Open("sqlite", u.String())
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	if _, err := db.Exec(`CREATE TABLE IF NOT EXISTS xattr_overlay (
		root_key TEXT NOT NULL,
		dev INTEGER NOT NULL,
		ino INTEGER NOT NULL,
		name TEXT NOT NULL,
		value BLOB,
		removed INTEGER NOT NULL CHECK (removed IN (0, 1)),
		PRIMARY KEY (root_key, dev, ino, name)
	)`); err != nil {
		db.Close()
		return nil, fmt.Errorf("创建 xattr 表: %w", err)
	}
	p := &Provider{db: db, rootKey: fmt.Sprintf("%s:%x:%x", root, st.Dev, st.Ino)}
	p.healthy.Store(true)
	return p, nil
}

func (p *Provider) Close() error { return p.db.Close() }

func managed(name string) bool {
	return strings.HasPrefix(name, "user.") ||
		name == "system.posix_acl_access" || name == "system.posix_acl_default"
}

func unsupported(err error) bool {
	return errors.Is(err, unix.EPERM) || errors.Is(err, unix.EACCES) ||
		errors.Is(err, unix.ENOTSUP) || errors.Is(err, unix.EOPNOTSUPP)
}

func hostGet(h fsgofer.XattrHostFile, name string) ([]byte, error) {
	buf := make([]byte, linux.XATTR_SIZE_MAX)
	var n int
	var err error
	if h.NoFollow {
		n, err = unix.Lgetxattr(h.Path, name, buf)
	} else {
		n, err = unix.Fgetxattr(h.FD, name, buf)
	}
	if err != nil {
		return nil, err
	}
	return buf[:n], nil
}

func hostSet(h fsgofer.XattrHostFile, name, value string, flags uint32) error {
	if h.NoFollow {
		return unix.Lsetxattr(h.Path, name, []byte(value), int(flags))
	}
	return unix.Fsetxattr(h.FD, name, []byte(value), int(flags))
}

func hostRemove(h fsgofer.XattrHostFile, name string) error {
	if h.NoFollow {
		return unix.Lremovexattr(h.Path, name)
	}
	return unix.Fremovexattr(h.FD, name)
}

func hostList(h fsgofer.XattrHostFile) ([]string, error) {
	buf := make([]byte, linux.XATTR_LIST_MAX)
	var n int
	var err error
	if h.NoFollow {
		n, err = unix.Llistxattr(h.Path, buf)
	} else {
		n, err = unix.Flistxattr(h.FD, buf)
	}
	if err != nil {
		return nil, err
	}
	var names []string
	for _, part := range bytes.Split(bytes.TrimSuffix(buf[:n], []byte{0}), []byte{0}) {
		if len(part) != 0 {
			names = append(names, string(part))
		}
	}
	return names, nil
}

func (p *Provider) check() error {
	if !p.healthy.Load() {
		return unix.EIO
	}
	return nil
}

func (p *Provider) lookup(ctx context.Context, q queryRower, id fsgofer.XattrFileID, name string) ([]byte, bool, bool, error) {
	var value []byte
	var removed int
	err := q.QueryRowContext(ctx,
		`SELECT value, removed FROM xattr_overlay WHERE root_key=? AND dev=? AND ino=? AND name=?`,
		p.rootKey, int64(id.Dev), int64(id.Ino), name).Scan(&value, &removed)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, false, false, nil
	}
	return value, removed != 0, true, err
}

type queryRower interface {
	QueryRowContext(context.Context, string, ...any) *sql.Row
}

func (p *Provider) Get(h fsgofer.XattrHostFile, name string, size uint32, getValueBuf func(uint32) []byte) (uint16, error) {
	if err := p.check(); err != nil {
		return 0, err
	}
	if !managed(name) {
		value, err := hostGet(h, name)
		if err != nil {
			return 0, err
		}
		return uint16(copy(getValueBuf(uint32(len(value))), value)), nil
	}
	id, err := h.ID()
	if err != nil {
		return 0, err
	}
	value, removed, found, err := p.lookup(context.Background(), p.db, id, name)
	if err != nil {
		return 0, err
	}
	if found && removed {
		return 0, unix.ENODATA
	}
	if !found {
		value, err = hostGet(h, name)
		if unsupported(err) {
			return 0, unix.ENODATA
		}
		if err != nil {
			return 0, err
		}
	}
	_ = size // Sentry performs the size check after receiving the complete value.
	return uint16(copy(getValueBuf(uint32(len(value))), value)), nil
}

func (p *Provider) withWrite(fn func(context.Context, *sql.Conn) error) error {
	ctx := context.Background()
	conn, err := p.db.Conn(ctx)
	if err != nil {
		return err
	}
	defer conn.Close()
	if _, err := conn.ExecContext(ctx, "BEGIN IMMEDIATE"); err != nil {
		return err
	}
	committed := false
	defer func() {
		if !committed {
			_, _ = conn.ExecContext(ctx, "ROLLBACK")
		}
	}()
	if err := fn(ctx, conn); err != nil {
		return err
	}
	if _, err := conn.ExecContext(ctx, "COMMIT"); err != nil {
		return err
	}
	committed = true
	return nil
}

func (p *Provider) exists(ctx context.Context, conn *sql.Conn, h fsgofer.XattrHostFile, id fsgofer.XattrFileID, name string) (bool, error) {
	_, removed, found, err := p.lookup(ctx, conn, id, name)
	if err != nil {
		return false, err
	}
	if found {
		return !removed, nil
	}
	_, err = hostGet(h, name)
	if err == nil {
		return true, nil
	}
	if errors.Is(err, unix.ENODATA) || unsupported(err) {
		return false, nil
	}
	return false, err
}

func (p *Provider) Set(h fsgofer.XattrHostFile, name, value string, flags uint32) error {
	if err := p.check(); err != nil {
		return err
	}
	if !managed(name) {
		return hostSet(h, name, value, flags)
	}
	if len(value) > linux.XATTR_SIZE_MAX || flags&^uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) != 0 ||
		flags == uint32(unix.XATTR_CREATE|unix.XATTR_REPLACE) {
		return unix.EINVAL
	}
	id, err := h.ID()
	if err != nil {
		return err
	}
	return p.withWrite(func(ctx context.Context, conn *sql.Conn) error {
		present, err := p.exists(ctx, conn, h, id, name)
		if err != nil {
			return err
		}
		if flags&unix.XATTR_CREATE != 0 && present {
			return unix.EEXIST
		}
		if flags&unix.XATTR_REPLACE != 0 && !present {
			return unix.ENODATA
		}
		_, err = conn.ExecContext(ctx, `INSERT INTO xattr_overlay(root_key,dev,ino,name,value,removed)
			VALUES(?,?,?,?,?,0) ON CONFLICT(root_key,dev,ino,name)
			DO UPDATE SET value=excluded.value, removed=0`,
			p.rootKey, int64(id.Dev), int64(id.Ino), name, []byte(value))
		return err
	})
}

func (p *Provider) List(h fsgofer.XattrHostFile, size uint64) ([]string, error) {
	if err := p.check(); err != nil {
		return nil, err
	}
	names, err := hostList(h)
	if unsupported(err) {
		names, err = nil, nil
	}
	if err != nil {
		return nil, err
	}
	id, err := h.ID()
	if err != nil {
		return nil, err
	}
	rows, err := p.db.Query(`SELECT name, removed FROM xattr_overlay WHERE root_key=? AND dev=? AND ino=?`,
		p.rootKey, int64(id.Dev), int64(id.Ino))
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	set := make(map[string]bool, len(names))
	for _, name := range names {
		set[name] = true
	}
	for rows.Next() {
		var name string
		var removed int
		if err := rows.Scan(&name, &removed); err != nil {
			return nil, err
		}
		if removed != 0 {
			delete(set, name)
		} else {
			set[name] = true
		}
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	names = names[:0]
	for name := range set {
		names = append(names, name)
	}
	sort.Strings(names)
	_ = size // The Sentry checks the encoded list size.
	return names, nil
}

func (p *Provider) Remove(h fsgofer.XattrHostFile, name string) error {
	if err := p.check(); err != nil {
		return err
	}
	if !managed(name) {
		return hostRemove(h, name)
	}
	id, err := h.ID()
	if err != nil {
		return err
	}
	return p.withWrite(func(ctx context.Context, conn *sql.Conn) error {
		present, err := p.exists(ctx, conn, h, id, name)
		if err != nil {
			return err
		}
		if !present {
			return unix.ENODATA
		}
		_, err = conn.ExecContext(ctx, `INSERT INTO xattr_overlay(root_key,dev,ino,name,value,removed)
			VALUES(?,?,?,?,NULL,1) ON CONFLICT(root_key,dev,ino,name)
			DO UPDATE SET value=NULL, removed=1`,
			p.rootKey, int64(id.Dev), int64(id.Ino), name)
		return err
	})
}

func (p *Provider) forget(id fsgofer.XattrFileID) {
	if err := p.check(); err != nil {
		return
	}
	_, err := p.db.Exec(`DELETE FROM xattr_overlay WHERE root_key=? AND dev=? AND ino=?`,
		p.rootKey, int64(id.Dev), int64(id.Ino))
	if err != nil {
		p.healthy.Store(false)
		log.Printf("xattr: inode 身份失效处理失败，后续请求返回 EIO: %v", err)
	}
}

func (p *Provider) InodeCreated(id fsgofer.XattrFileID)  { p.forget(id) }
func (p *Provider) InodeUnlinked(id fsgofer.XattrFileID) { p.forget(id) }
