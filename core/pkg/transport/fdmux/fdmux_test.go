//go:build linux || android

package fdmux

import (
	"context"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/go-kratos/kratos/v3/middleware"
	"github.com/go-kratos/kratos/v3/transport"
	"golang.org/x/sys/unix"
)

type testHeader map[string][]string

func (h testHeader) Get(key string) string {
	if values := h[strings.ToLower(key)]; len(values) != 0 {
		return values[0]
	}
	return ""
}
func (h testHeader) Set(key, value string) { h[strings.ToLower(key)] = []string{value} }
func (h testHeader) Add(key, value string) {
	h[strings.ToLower(key)] = append(h[strings.ToLower(key)], value)
}
func (h testHeader) Keys() []string {
	keys := make([]string, 0, len(h))
	for key := range h {
		keys = append(keys, key)
	}
	return keys
}
func (h testHeader) Values(key string) []string { return h[strings.ToLower(key)] }

type testTransport struct {
	endpoint string
	header   testHeader
}

func (tr testTransport) Kind() transport.Kind            { return transport.KindGRPC }
func (tr testTransport) Endpoint() string                { return tr.endpoint }
func (tr testTransport) Operation() string               { return "/rosetta.test/Transfer" }
func (tr testTransport) RequestHeader() transport.Header { return tr.header }
func (tr testTransport) ReplyHeader() transport.Header   { return testHeader{} }

func newMemfd(t *testing.T, content byte) int {
	t.Helper()
	fd, err := unix.MemfdCreate("rosetta-fdmux-test", unix.MFD_CLOEXEC)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := unix.Write(fd, []byte{content}); err != nil {
		t.Fatal(err)
	}
	return fd
}

func TestControlRPCOwnership(t *testing.T) {
	name := fmt.Sprintf("rosetta.fdmux.test.%d", os.Getpid())
	r := NewRendezvous()
	side, err := ServeSide(name, r)
	if err != nil {
		t.Fatal(err)
	}
	defer side.Close()

	for _, claim := range []bool{true, false} {
		source := newMemfd(t, 0x5a)
		header := testHeader{}
		clientTr := testTransport{endpoint: "passthrough:///" + name, header: header}
		var receiver int
		server := Server(r)(func(ctx context.Context, _ any) (any, error) {
			box := ctx.Value(incomingKey{}).(*incoming)
			receiver = box.fds[0]
			if claim {
				fds, err := Claim(ctx)
				if err != nil {
					return nil, err
				}
				if len(fds) != 1 || fds[0] != receiver {
					return nil, fmt.Errorf("认领结果错误")
				}
			}
			return "ok", nil
		})
		client := Client(name)(func(ctx context.Context, req any) (any, error) {
			serverCtx := transport.NewServerContext(ctx, testTransport{header: header})
			return server(serverCtx, req)
		})
		ctx := transport.NewClientContext(WithFds(context.Background(), source), clientTr)
		result, err := client(ctx, nil)
		if err != nil || result != "ok" {
			t.Fatalf("RPC: %v, %v", result, err)
		}
		if _, err := unix.FcntlInt(uintptr(source), unix.F_GETFD, 0); err != unix.EBADF {
			t.Fatalf("发送方 FD 未移交并关闭: %v", err)
		}
		if claim {
			var value [1]byte
			if _, err := unix.Pread(receiver, value[:], 0); err != nil || value[0] != 0x5a {
				t.Fatalf("已领取 FD 失效: %x, %v", value, err)
			}
			_ = unix.Close(receiver)
		} else if _, err := unix.FcntlInt(uintptr(receiver), unix.F_GETFD, 0); err != unix.EBADF {
			t.Fatalf("未领取 FD 未自动关闭: %v", err)
		}
	}
}

func TestDiscoveryTargetCannotCarryFD(t *testing.T) {
	fd := newMemfd(t, 1)
	tr := testTransport{endpoint: "discovery:///rosetta.worker", header: testHeader{}}
	called := false
	h := Client("worker-1")(middleware.Handler(func(context.Context, any) (any, error) {
		called = true
		return nil, nil
	}))
	ctx := transport.NewClientContext(WithFds(context.Background(), fd), tr)
	_, err := h(ctx, nil)
	if err == nil || called {
		t.Fatalf("发现目标应拒带 FD: %v", err)
	}
	if _, err := unix.FcntlInt(uintptr(fd), unix.F_GETFD, 0); err != unix.EBADF {
		t.Fatalf("拒绝时源 FD 未关闭: %v", err)
	}
}

func TestRPCFirstAndOrphanCleanup(t *testing.T) {
	name := fmt.Sprintf("rosetta.fdmux.wait.%d", os.Getpid())
	r := NewRendezvous()
	side, err := ServeSide(name, r)
	if err != nil {
		t.Fatal(err)
	}
	defer side.Close()
	value, err := newCookie()
	if err != nil {
		t.Fatal(err)
	}
	result := make(chan []int, 1)
	go func() {
		fds, err := r.Wait(context.Background(), value, 3*time.Second)
		if err == nil {
			result <- fds
		} else {
			result <- nil
		}
	}()
	deadline := time.Now().Add(time.Second)
	for {
		r.mu.Lock()
		_, registered := r.entries[value]
		r.mu.Unlock()
		if registered {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("RPC 等待者未登记")
		}
		time.Sleep(time.Millisecond)
	}
	source := newMemfd(t, 0x31)
	if err := sendSide(context.Background(), SideName(name), value, []int{source}); err != nil {
		t.Fatal(err)
	}
	_ = unix.Close(source)
	fds := <-result
	if len(fds) != 1 {
		t.Fatalf("RPC 先到未会合: %v", fds)
	}
	var data [1]byte
	if _, err := unix.Pread(fds[0], data[:], 0); err != nil || data[0] != 0x31 {
		t.Fatalf("ACK 后接收件失效: %x, %v", data, err)
	}
	_ = unix.Close(fds[0])

	orphan, err := newCookie()
	if err != nil {
		t.Fatal(err)
	}
	source = newMemfd(t, 0x32)
	if err := sendSide(context.Background(), SideName(name), orphan, []int{source}); err != nil {
		t.Fatal(err)
	}
	_ = unix.Close(source)
	r.mu.Lock()
	received := r.entries[orphan].fds[0]
	r.mu.Unlock()
	r.Close()
	if _, err := unix.FcntlInt(uintptr(received), unix.F_GETFD, 0); err != unix.EBADF {
		t.Fatalf("服务关闭未回收未认领 FD: %v", err)
	}
}
