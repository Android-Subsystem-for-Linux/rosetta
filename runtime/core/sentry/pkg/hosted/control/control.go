//go:build linux

// Package control 承载 sentry 到 executor 的预连接 D-Bus P2P 宿主控制。
// 消息分帧、serial 和回复匹配由 godbus 管理,不改 systrap 共享协议。
package control

import (
	"context"
	"fmt"
	"net"
	"os"
	"strconv"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/files"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
)

const (
	objectPath        = dbus.ObjectPath("/com/github/rosetta/Executor")
	executorInterface = "com.github.rosetta.ExecutorControl"
	callTimeout       = 5 * time.Second
	sentryPath        = dbus.ObjectPath("/com/github/rosetta/Sentry")
	sentryInterface   = "com.github.rosetta.SentryControl"
)

type Client struct {
	mu             sync.Mutex
	connection     *dbus.Conn
	socket         net.Conn
	opened         bool
	closed         bool
	snapshotWake   chan struct{}
	latestSnapshot *Snapshot
}

// Snapshot is the latest received FD snapshot. D-Bus carries its three fields
// as native uint32 arguments; it is not a separately encoded message.
type Snapshot struct {
	SoftLimit uint32
	OpenCount uint32
	Reserve   uint32
}

// The reverse RPC acknowledges only receipt. It must never acquire the
// mapping mutex, publish FilesUpdated, or wait for the budget to be applied.
func (c *Client) fdSnapshot(softLimit, openCount, reserve uint32) *dbus.Error {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closed {
		return dbus.MakeFailedError(dbus.ErrClosed)
	}
	if softLimit > 1<<31-1 || openCount > 1<<31-1 || reserve == 0 || reserve > 1<<31-1 {
		return dbus.MakeFailedError(fmt.Errorf("executor control: invalid FD snapshot"))
	}
	// Reply writes also need a fresh deadline after a long idle period. The
	// connection is duplex; an expired earlier FilesUpdated deadline cannot be
	// left in place for this method reply.
	if err := c.socket.SetWriteDeadline(time.Now().Add(callTimeout)); err != nil {
		return dbus.MakeFailedError(err)
	}
	c.latestSnapshot = &Snapshot{SoftLimit: softLimit, OpenCount: openCount, Reserve: reserve}
	select {
	case c.snapshotWake <- struct{}{}:
	default:
	}
	return nil
}

func (c *Client) SnapshotChanged() <-chan struct{} {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.snapshotWake
}

// TakeSnapshot coalesces notifications in a single latest-value mailbox.
// The returned message is immutable; applying it belongs to the mapping owner.
func (c *Client) TakeSnapshot() *Snapshot {
	c.mu.Lock()
	defer c.mu.Unlock()
	snapshot := c.latestSnapshot
	c.latestSnapshot = nil
	return snapshot
}

// WaitSnapshot receives the executor's initial push; no query RPC is sent.
func (c *Client) WaitSnapshot(ctx context.Context) (*Snapshot, error) {
	ctx, cancel := context.WithTimeout(ctx, callTimeout)
	defer cancel()
	for {
		if snapshot := c.TakeSnapshot(); snapshot != nil {
			return snapshot, nil
		}
		select {
		case <-c.SnapshotChanged():
		case <-c.Done():
			return nil, dbus.ErrClosed
		case <-ctx.Done():
			_ = c.Close()
			return nil, ctx.Err()
		}
	}
}

// OpenFD 接收客户端端点所有权。必须与 executor 服务端握手并行执行,
// 只允许 EXTERNAL,不调用总线 Hello,也不协商映射 FD。
func (c *Client) OpenFD(fd int) error {
	file := os.NewFile(uintptr(fd), "executor-control")
	if file == nil {
		return unix.EBADF
	}
	stream, err := net.FileConn(file)
	_ = file.Close()
	if err != nil {
		return err
	}
	c.mu.Lock()
	if c.opened || c.closed {
		c.mu.Unlock()
		_ = stream.Close()
		return fmt.Errorf("executor control: 已打开或关闭")
	}
	c.opened, c.socket = true, stream
	c.snapshotWake = make(chan struct{}, 1)
	c.mu.Unlock()
	_ = stream.SetDeadline(time.Now().Add(callTimeout))
	connection, err := dbus.DialUnix(stream.(*net.UnixConn))
	if err == nil {
		err = connection.ExportMethodTable(map[string]any{"FdSnapshot": c.fdSnapshot}, sentryPath, sentryInterface)
	}
	if err == nil {
		err = connection.Auth([]dbus.Auth{dbus.AuthExternal(strconv.Itoa(os.Getuid()))})
	}
	if err == nil {
		if !connection.SupportsUnixFDs() {
			err = fmt.Errorf("executor control: 对端不支持 UNIX_FD")
		}
	}
	if err == nil {
		err = stream.SetDeadline(time.Time{})
	}
	if err != nil {
		if connection != nil {
			_ = connection.Close()
		} else {
			_ = stream.Close()
		}
		return err
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.closed {
		_ = connection.Close()
		return fmt.Errorf("executor control: 握手期间关闭")
	}
	c.connection = connection
	return nil
}

func (c *Client) Close() error {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return nil
	}
	c.closed = true
	connection, socket := c.connection, c.socket
	c.connection, c.socket = nil, nil
	c.latestSnapshot = nil
	c.mu.Unlock()
	if connection != nil {
		return connection.Close()
	}
	if socket != nil {
		return socket.Close()
	}
	return nil
}

// FilesUpdated borrows a prepared batch until the receiver confirms its own
// references. A failed/unknown result closes the existing control connection.
func (c *Client) FilesUpdated(ctx context.Context, update *files.Update) (uint64, error) {
	c.mu.Lock()
	connection, socket := c.connection, c.socket
	c.mu.Unlock()
	if connection == nil {
		return 0, dbus.ErrClosed
	}
	ctx, cancel := context.WithTimeout(ctx, callTimeout)
	defer cancel()
	if err := ctx.Err(); err != nil {
		return 0, err
	}
	if err := socket.SetWriteDeadline(time.Now().Add(callTimeout)); err != nil {
		_ = c.Close()
		return 0, err
	}
	fds := make([]dbus.UnixFD, len(update.Files))
	for i, file := range update.Files {
		fds[i] = dbus.UnixFD(file.Fd())
	}
	body := []any{update.BaseRevision, update.Revision, update.Descriptors,
		update.Upsert, update.Removed, update.Retired, fds}
	message := &dbus.Message{
		Type: dbus.TypeMethodCall,
		Headers: map[dbus.HeaderField]dbus.Variant{
			dbus.FieldPath:      dbus.MakeVariant(objectPath),
			dbus.FieldInterface: dbus.MakeVariant(executorInterface),
			dbus.FieldMember:    dbus.MakeVariant("FilesUpdated"),
			dbus.FieldSignature: dbus.MakeVariant(dbus.SignatureOf(body...)),
		},
		Body: body,
	}
	call := <-connection.SendWithContext(ctx, message, nil).Done
	if call.Err != nil {
		_ = c.Close()
		return 0, call.Err
	}
	var applied uint64
	if err := call.Store(&applied); err != nil {
		_ = c.Close()
		return 0, err
	}
	if applied != update.Revision {
		_ = c.Close()
		return 0, fmt.Errorf("mapping resources: acknowledged %d, expected %d", applied, update.Revision)
	}
	return applied, nil
}

// SetProcessName updates diagnostic host names without changing mapping state.
// A method error is not a mapping failure and must not revoke the connection.
func (c *Client) SetProcessName(ctx context.Context, name string) error {
	c.mu.Lock()
	connection, socket := c.connection, c.socket
	c.mu.Unlock()
	if connection == nil {
		return dbus.ErrClosed
	}
	ctx, cancel := context.WithTimeout(ctx, callTimeout)
	defer cancel()
	if err := ctx.Err(); err != nil {
		return err
	}
	if err := socket.SetWriteDeadline(time.Now().Add(callTimeout)); err != nil {
		return err
	}
	body := []any{[]byte(name)}
	message := &dbus.Message{
		Type: dbus.TypeMethodCall,
		Headers: map[dbus.HeaderField]dbus.Variant{
			dbus.FieldPath:      dbus.MakeVariant(objectPath),
			dbus.FieldInterface: dbus.MakeVariant(executorInterface),
			dbus.FieldMember:    dbus.MakeVariant("SetProcessName"),
			dbus.FieldSignature: dbus.MakeVariant(dbus.SignatureOf(body...)),
		},
		Body: body,
	}
	return (<-connection.SendWithContext(ctx, message, nil).Done).Err
}

func (c *Client) Done() <-chan struct{} {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.connection != nil {
		return c.connection.Context().Done()
	}
	done := make(chan struct{})
	close(done)
	return done
}
