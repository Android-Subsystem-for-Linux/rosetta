//go:build linux || android

// Package uds 给 Kratos gRPC 提供同 UID 的 Android 抽象 Unix 套接字。
package uds

import (
	"context"
	"fmt"
	"net"
	"strings"

	"github.com/LukeXeon/rosetta/core/pkg/transport/fdpass"
)

func validName(name string) bool {
	return name != "" && len(name) <= 90 && !strings.ContainsRune(name, 0) && !strings.HasPrefix(name, "@")
}

func DirectTarget(name string) string { return "passthrough:///" + name }

func NameOfEndpoint(endpoint string) string {
	const prefix = "passthrough:///"
	if !strings.HasPrefix(endpoint, prefix) {
		return ""
	}
	name := strings.TrimPrefix(endpoint, prefix)
	if !validName(name) || strings.Contains(name, "/") {
		return ""
	}
	return name
}

func Dial(ctx context.Context, name string) (net.Conn, error) {
	if !validName(name) {
		return nil, fmt.Errorf("uds: 端点名非法")
	}
	conn, err := (&net.Dialer{}).DialContext(ctx, "unix", "@"+name)
	if err != nil {
		return nil, err
	}
	uc, ok := conn.(*net.UnixConn)
	if !ok {
		_ = conn.Close()
		return nil, fmt.Errorf("uds: 端点不是 Unix socket")
	}
	if err := fdpass.CheckSameUID(uc); err != nil {
		_ = uc.Close()
		return nil, err
	}
	return uc, nil
}

type listener struct{ *net.UnixListener }

func (l *listener) Accept() (net.Conn, error) {
	for {
		conn, err := l.AcceptUnix()
		if err != nil {
			return nil, err
		}
		if err := fdpass.CheckSameUID(conn); err == nil {
			return conn, nil
		}
		_ = conn.Close()
	}
}

func Listen(name string) (net.Listener, error) {
	if !validName(name) {
		return nil, fmt.Errorf("uds: 端点名非法")
	}
	l, err := net.ListenUnix("unix", &net.UnixAddr{Name: "@" + name, Net: "unix"})
	if err != nil {
		return nil, err
	}
	return &listener{l}, nil
}
