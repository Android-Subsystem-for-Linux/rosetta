//go:build android && arm64

// runsc 是设备侧测试入口。它在本机监听一条 TCP 管道,经门铃唤起
// SupervisorService,随后用轻量帧协议通信(1B 类型 + 4B 大端长度 +
// 载荷);容器语义全在 app 侧,本进程无需 ART 或 libgojni。
package main

import (
	"crypto/rand"
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"strconv"
	"sync"
	"time"
)

const (
	frameToken    = 0x01
	frameStart    = 0x02
	frameStdin    = 0x03
	frameStdinEOF = 0x04
	frameStdout   = 0x11
	frameStderr   = 0x12
	frameExit     = 0x13
	frameError    = 0x14
)

const edgeComponent = "com.github.rosetta.app/com.github.rosetta.processes.SupervisorService"

func writeFrame(w io.Writer, kind byte, payload []byte) error {
	var head [5]byte
	head[0] = kind
	binary.BigEndian.PutUint32(head[1:], uint32(len(payload)))
	if _, err := w.Write(head[:]); err != nil {
		return err
	}
	if len(payload) == 0 {
		return nil
	}
	_, err := w.Write(payload)
	return err
}

func readFrame(r io.Reader) (byte, []byte, error) {
	var head [5]byte
	if _, err := io.ReadFull(r, head[:]); err != nil {
		return 0, nil, err
	}
	payload := make([]byte, binary.BigEndian.Uint32(head[1:]))
	if len(payload) > 0 {
		if _, err := io.ReadFull(r, payload); err != nil {
			return 0, nil, err
		}
	}
	return head[0], payload, nil
}

func token() (string, error) {
	var b [8]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(b[:]), nil
}

func ring(port int, token string) error {
	cmd := exec.Command("/system/bin/am", "start-foreground-service", "-n", edgeComponent,
		"--ei", "rosetta.edge.port", strconv.Itoa(port),
		"--es", "rosetta.edge.token", token)
	cmd.Stdout, cmd.Stderr = io.Discard, os.Stderr
	return cmd.Run()
}

func serve(conn net.Conn, token string, argv []string) int {
	defer func() { _ = conn.Close() }()
	/* 先收 token,再发 Start(argv)。 */
	kind, payload, err := readFrame(conn)
	if err != nil || kind != frameToken || string(payload) != token {
		fmt.Fprintf(os.Stderr, "runsc 接入令牌校验失败\n")
		return 1
	}
	joined := []byte(argv[0])
	for _, arg := range argv[1:] {
		joined = append(joined, 0)
		joined = append(joined, arg...)
	}
	if err := writeFrame(conn, frameStart, joined); err != nil {
		fmt.Fprintf(os.Stderr, "runsc 启动帧失败: %v\n", err)
		return 1
	}
	var closeStdin sync.Once
	go func() {
		buf := make([]byte, 16*1024)
		for {
			n, err := os.Stdin.Read(buf)
			if n > 0 {
				if writeFrame(conn, frameStdin, buf[:n]) != nil {
					return
				}
			}
			if err != nil {
				closeStdin.Do(func() { _ = writeFrame(conn, frameStdinEOF, nil) })
				return
			}
		}
	}()
	for {
		kind, payload, err := readFrame(conn)
		if err != nil {
			fmt.Fprintf(os.Stderr, "runsc 接入流中断: %v\n", err)
			return 1
		}
		switch kind {
		case frameStdout:
			_, _ = os.Stdout.Write(payload)
		case frameStderr:
			_, _ = os.Stderr.Write(payload)
		case frameExit:
			if len(payload) == 4 {
				return int(int32(binary.BigEndian.Uint32(payload)))
			}
			return 1
		case frameError:
			fmt.Fprintln(os.Stderr, string(payload))
			return 1
		}
	}
}

func run() int {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		fmt.Fprintf(os.Stderr, "runsc 监听失败: %v\n", err)
		return 1
	}
	defer func() { _ = listener.Close() }()
	port := listener.Addr().(*net.TCPAddr).Port
	tok, err := token()
	if err != nil {
		fmt.Fprintf(os.Stderr, "runsc 令牌失败: %v\n", err)
		return 1
	}
	accepted := make(chan net.Conn, 1)
	go func() {
		conn, err := listener.Accept()
		if err == nil {
			accepted <- conn
		}
	}()
	deadline := time.NewTimer(90 * time.Second)
	defer deadline.Stop()
	for {
		if err := ring(port, tok); err != nil {
			fmt.Fprintf(os.Stderr, "runsc 门铃失败: %v\n", err)
		}
		select {
		case conn := <-accepted:
			return serve(conn, tok, os.Args)
		case <-deadline.C:
			fmt.Fprintln(os.Stderr, "runsc 接入超时")
			return 1
		case <-time.After(3 * time.Second):
		}
	}
}

func main() { os.Exit(run()) }
