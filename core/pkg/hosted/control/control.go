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

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/files"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

const (
	objectPath    = dbus.ObjectPath("/com/github/rosetta/Executor")
	interfaceName = "com.github.rosetta.ExecutorControl"
	callTimeout   = 5 * time.Second
)

type Client struct {
	mu         sync.Mutex
	connection *dbus.Conn
	socket     net.Conn
	opened     bool
	closed     bool
}

// ResourceUsage samples native process headroom without taking the mapping
// transaction lock. It never changes the acknowledged descriptor table.
func (c *Client) ResourceUsage(ctx context.Context) (*hostedpb.ExecutorResourceUsage, error) {
	c.mu.Lock()
	connection, socket := c.connection, c.socket
	c.mu.Unlock()
	if connection == nil {
		return nil, dbus.ErrClosed
	}
	ctx, cancel := context.WithTimeout(ctx, callTimeout)
	defer cancel()
	if err := socket.SetWriteDeadline(time.Now().Add(callTimeout)); err != nil {
		_ = c.Close()
		return nil, err
	}
	var encoded []byte
	// P2P has no destination bus name. Object.Call would encode an empty
	// Destination header, which the native D-Bus peer correctly rejects.
	message := &dbus.Message{Type: dbus.TypeMethodCall, Headers: map[dbus.HeaderField]dbus.Variant{
		dbus.FieldPath: dbus.MakeVariant(objectPath), dbus.FieldInterface: dbus.MakeVariant(interfaceName),
		dbus.FieldMember: dbus.MakeVariant("ResourceUsage"),
	}}
	call := <-connection.SendWithContext(ctx, message, nil).Done
	err := call.Store(&encoded)
	usage := &hostedpb.ExecutorResourceUsage{}
	if err == nil {
		err = proto.Unmarshal(encoded, usage)
	}
	if err == nil && (usage.FdSoftLimit == 0 || usage.FdSoftLimit > 1<<31-1 || usage.SampledMonotonicNs == 0) {
		err = fmt.Errorf("executor control: invalid resource usage")
	}
	if err != nil {
		_ = c.Close()
		return nil, err
	}
	return usage, nil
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
	c.mu.Unlock()
	_ = stream.SetDeadline(time.Now().Add(callTimeout))
	connection, err := dbus.DialUnix(stream.(*net.UnixConn))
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
			dbus.FieldInterface: dbus.MakeVariant(interfaceName),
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
