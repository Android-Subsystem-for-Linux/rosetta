//go:build linux

// Package control 承载 sentry 到 executor 的预连接 D-Bus P2P 宿主控制。
// 消息分帧、serial 和回复匹配由 godbus 管理,不改 systrap 共享协议。
package control

import (
	"context"
	"errors"
	"fmt"
	"net"
	"os"
	"strconv"
	"sync"
	"time"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/cache"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/files"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
)

const (
	objectPath     = dbus.ObjectPath("/com/github/rosetta/Executor")
	interfaceName  = "com.github.rosetta.ExecutorControl"
	callTimeout    = 5 * time.Second
	maximumPending = 32
)

type Client struct {
	Cache      *cache.Store
	Resources  assets.Resources
	mu         sync.Mutex
	connection *dbus.Conn
	socket     net.Conn
	opened     bool
	closed     bool
	pending    chan struct{}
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
	c.pending = make(chan struct{}, maximumPending)
	c.mu.Unlock()
	_ = stream.SetDeadline(time.Now().Add(callTimeout))
	handler, err := cache.NewServer(c.Cache, stream, c.Resources)
	if err != nil {
		_ = stream.Close()
		return err
	}
	defer func() {
		if err != nil {
			handler.Close()
		}
	}()
	connection, err := dbus.DialUnix(stream.(*net.UnixConn), dbus.WithHandler(handler))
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
		handler.Close()
		_ = connection.Close()
		return fmt.Errorf("executor control: 握手期间关闭")
	}
	c.connection = connection
	go c.synchronize(handler, connection)
	return nil
}

// Tgkill 保留原始参数和 errno。超时/取消可能发生在信号已提交之后,
// 因此不重发;断线错误也不能被当成成功。
func (c *Client) Tgkill(ctx context.Context, tgid, tid, signo int32) error {
	c.mu.Lock()
	connection, socket, pending := c.connection, c.socket, c.pending
	c.mu.Unlock()
	if connection == nil {
		return fmt.Errorf("executor control: 连接未就绪")
	}
	ctx, cancel := context.WithTimeout(ctx, callTimeout)
	defer cancel()
	if err := ctx.Err(); err != nil {
		return err
	}
	select {
	case pending <- struct{}{}:
		defer func() { <-pending }()
	case <-ctx.Done():
		return ctx.Err()
	}
	// godbus 的编码写入是同步的,仅取消回复等待不能中止阻塞 Write。
	// 通道只承载短整数请求且 pending 有上限;给实际 socket 写入期限。
	if err := socket.SetWriteDeadline(time.Now().Add(callTimeout)); err != nil {
		return err
	}
	message := &dbus.Message{
		Type: dbus.TypeMethodCall,
		Headers: map[dbus.HeaderField]dbus.Variant{
			dbus.FieldPath:      dbus.MakeVariant(objectPath),
			dbus.FieldInterface: dbus.MakeVariant(interfaceName),
			dbus.FieldMember:    dbus.MakeVariant("Tgkill"),
			dbus.FieldSignature: dbus.MakeVariant(dbus.SignatureOf(tgid, tid, signo)),
		},
		Body: []any{tgid, tid, signo},
	}
	// P2P 没有 destination,而 Object("", path) 会写入非法空字段。
	if signo == int32(unix.SIGKILL) {
		// 会结束代理自身的原始宿主调用不等待回复。实际死亡由原生连接/Binder 确认。
		message.Flags |= dbus.FlagNoReplyExpected
		return connection.SendWithContext(ctx, message, nil).Err
	}
	call := <-connection.SendWithContext(ctx, message, nil).Done
	if call.Err != nil {
		return call.Err
	}
	var errno int32
	if err := call.Store(&errno); err != nil {
		return err
	}
	if errno < 0 || errno > 4095 {
		return fmt.Errorf("executor control: 非法 errno %d", errno)
	}
	if errno != 0 {
		return unix.Errno(errno)
	}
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

// CachesUpdated sends one complete net-change interval to the same executor
// object used by Tgkill and FilesUpdated. Only the cache synchronizer waits.
func (c *Client) CachesUpdated(ctx context.Context, delta *cache.Delta) (uint64, error) {
	c.mu.Lock()
	connection, socket := c.connection, c.socket
	c.mu.Unlock()
	if connection == nil {
		return 0, dbus.ErrClosed
	}
	ctx, cancel := context.WithTimeout(ctx, callTimeout)
	defer cancel()
	if err := socket.SetWriteDeadline(time.Now().Add(callTimeout)); err != nil {
		return 0, err
	}
	body := []any{delta.BaseRevision, delta.Revision, delta.Available, delta.Upsert, delta.Removed}
	message := &dbus.Message{
		Type: dbus.TypeMethodCall,
		Headers: map[dbus.HeaderField]dbus.Variant{
			dbus.FieldPath:      dbus.MakeVariant(objectPath),
			dbus.FieldInterface: dbus.MakeVariant(interfaceName),
			dbus.FieldMember:    dbus.MakeVariant("CachesUpdated"),
			dbus.FieldSignature: dbus.MakeVariant(dbus.SignatureOf(body...)),
		},
		Body: body,
	}
	call := <-connection.SendWithContext(ctx, message, nil).Done
	if call.Err != nil {
		return 0, call.Err
	}
	var applied uint64
	if err := call.Store(&applied); err != nil {
		return 0, err
	}
	return applied, nil
}
func (c *Client) synchronize(handler *cache.Server, connection *dbus.Conn) {
	defer handler.Close()
	feed := handler.Updates()
	if feed == nil {
		<-connection.Context().Done()
		return
	}
	for {
		if delta := feed.Next(); delta != nil {
			applied, err := c.CachesUpdated(connection.Context(), delta)
			if err == nil && applied >= delta.Revision {
				feed.Acknowledge(delta, applied)
				continue
			}
			var remote dbus.Error
			if errors.As(err, &remote) && remote.Name == "com.github.rosetta.Cache.Error.OutOfSync" {
				feed.Pause(delta)
				continue
			}
			// A receiver can be between the full reply and its atomic install.
			// Unknown results retry the same interval; no new business ACK.
			timer := time.NewTimer(25 * time.Millisecond)
			select {
			case <-timer.C:
			case <-connection.Context().Done():
				timer.Stop()
				return
			}
			continue
		}
		select {
		case <-feed.Changed():
		case <-connection.Context().Done():
			return
		}
	}
}
