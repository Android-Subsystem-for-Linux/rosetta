//go:build linux || android

// Package fdpass 提供两种 FD 通道共用的 UDS、UID 与 SCM_RIGHTS 边界。
package fdpass

import (
	"context"
	"fmt"
	"net"
	"os"
	"strings"

	"golang.org/x/sys/unix"
)

const network = "unixpacket"

func address(name string) (string, error) {
	if name == "" || len(name) > 90 || strings.ContainsRune(name, 0) || strings.HasPrefix(name, "@") {
		return "", fmt.Errorf("fdpass: 无效的抽象 UDS 名称")
	}
	return "@" + name, nil
}

func Listen(name string) (*net.UnixListener, error) {
	addr, err := address(name)
	if err != nil {
		return nil, err
	}
	return net.ListenUnix(network, &net.UnixAddr{Name: addr, Net: network})
}

func DialSameUID(ctx context.Context, name string) (*net.UnixConn, error) {
	addr, err := address(name)
	if err != nil {
		return nil, err
	}
	conn, err := (&net.Dialer{}).DialContext(ctx, network, addr)
	if err != nil {
		return nil, err
	}
	uc, ok := conn.(*net.UnixConn)
	if !ok {
		_ = conn.Close()
		return nil, fmt.Errorf("fdpass: 端点不是 Unix socket")
	}
	if err := CheckSameUID(uc); err != nil {
		_ = uc.Close()
		return nil, err
	}
	return uc, nil
}

func AcceptSameUID(listener *net.UnixListener) (*net.UnixConn, error) {
	for {
		conn, err := listener.AcceptUnix()
		if err != nil {
			return nil, err
		}
		if err := CheckSameUID(conn); err == nil {
			return conn, nil
		}
		_ = conn.Close()
	}
}

func CheckSameUID(conn *net.UnixConn) error {
	raw, err := conn.SyscallConn()
	if err != nil {
		return err
	}
	var cred *unix.Ucred
	var sockErr error
	if err := raw.Control(func(fd uintptr) {
		cred, sockErr = unix.GetsockoptUcred(int(fd), unix.SOL_SOCKET, unix.SO_PEERCRED)
	}); err != nil {
		return err
	}
	if sockErr != nil {
		return sockErr
	}
	if cred == nil || cred.Uid != uint32(os.Geteuid()) {
		return fmt.Errorf("fdpass: 对端 UID 不匹配")
	}
	return nil
}

// Send 发一条 SOCK_SEQPACKET 消息，不取得源 FD 所有权。
func Send(conn *net.UnixConn, payload []byte, fds []int) error {
	if len(payload) == 0 || len(fds) == 0 || len(fds) > 8 {
		return fmt.Errorf("fdpass: 消息形态非法")
	}
	for _, fd := range fds {
		if fd < 0 {
			return fmt.Errorf("fdpass: 无效的源 FD")
		}
	}
	raw, err := conn.SyscallConn()
	if err != nil {
		return err
	}
	rights := unix.UnixRights(fds...)
	var sendErr error
	var n int
	if err := raw.Write(func(fd uintptr) bool {
		n, sendErr = unix.SendmsgN(int(fd), payload, rights, nil, 0)
		if sendErr == unix.EINTR || sendErr == unix.EAGAIN {
			sendErr = nil
			return false
		}
		return true
	}); err != nil {
		return err
	}
	if sendErr != nil {
		return sendErr
	}
	if n != len(payload) {
		return fmt.Errorf("fdpass: 数据包只发送 %d/%d 字节", n, len(payload))
	}
	return nil
}

// Recv 收一条完整消息。成功时接收 FD 归调用者；任何错误都会关闭已收 FD。
func Recv(conn *net.UnixConn, maxPayload, maxFDs int) ([]byte, []int, error) {
	if maxPayload <= 0 || maxFDs <= 0 || maxFDs > 8 {
		return nil, nil, fmt.Errorf("fdpass: 接收上限非法")
	}
	raw, err := conn.SyscallConn()
	if err != nil {
		return nil, nil, err
	}
	payload := make([]byte, maxPayload)
	oob := make([]byte, unix.CmsgSpace(4*maxFDs))
	var n, oobn, flags int
	var recvErr error
	if err := raw.Read(func(fd uintptr) bool {
		n, oobn, flags, _, recvErr = unix.Recvmsg(int(fd), payload, oob, unix.MSG_CMSG_CLOEXEC)
		if recvErr == unix.EINTR || recvErr == unix.EAGAIN {
			recvErr = nil
			return false
		}
		return true
	}); err != nil {
		return nil, nil, err
	}
	if recvErr != nil {
		return nil, nil, recvErr
	}
	var received []int
	closeReceived := func() {
		for _, fd := range received {
			_ = unix.Close(fd)
		}
	}
	msgs, parseErr := unix.ParseSocketControlMessage(oob[:oobn])
	// ParseSocketControlMessage 可同时返回已经解析的前缀和错误。
	// 内核已安装的这些 FD 必须收集后关闭，不能在错误处直接返回。
	validControl := parseErr == nil
	for _, msg := range msgs {
		if msg.Header.Level != unix.SOL_SOCKET || msg.Header.Type != unix.SCM_RIGHTS {
			validControl = false
			continue
		}
		fds, rightsErr := unix.ParseUnixRights(&msg)
		received = append(received, fds...)
		if rightsErr != nil {
			validControl = false
			continue
		}
	}
	if n <= 0 || !validControl || flags&(unix.MSG_CTRUNC|unix.MSG_TRUNC) != 0 || len(received) == 0 || len(received) > maxFDs {
		closeReceived()
		return nil, nil, fmt.Errorf("fdpass: 不完整或异常的 FD 消息")
	}
	return payload[:n], received, nil
}
