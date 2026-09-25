//go:build linux || android

package rendezvous

import (
	"context"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/transport/uds"
)

func TestSingleUseAnnounce(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	runtime, err := NewRuntime(fmt.Sprintf("sentry-probe-%d", os.Getpid()))
	if err != nil {
		t.Fatal(err)
	}
	go runtime.Start(ctx)
	defer func() {
		stop, end := context.WithTimeout(context.Background(), 2*time.Second)
		defer end()
		if err := runtime.Stop(stop); err != nil {
			t.Errorf("停止会合服务: %v", err)
		}
	}()
	nonce := strings.Repeat("a", 32)
	waiter, err := runtime.Broker().Expect(ctx, "container-a", nonce)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := runtime.Broker().Expect(ctx, "container-a", nonce); err == nil {
		t.Fatal("重复 nonce 不应登记")
	}
	message := Announcement{
		ContainerID: "container-a", WorkerID: "worker-a",
		Endpoint: uds.DirectTarget("rosetta.worker.worker-a"),
		GuestLo:  0x100000000, GuestHi: 0x400000000,
	}
	if err := Announce(ctx, runtime.Endpoint(), Announcement{
		ContainerID: "container-b", WorkerID: message.WorkerID,
		Endpoint: message.Endpoint, GuestLo: message.GuestLo, GuestHi: message.GuestHi,
	}, nonce); err == nil {
		t.Fatal("容器不匹配的通告不应被接受")
	}
	if err := Announce(ctx, runtime.Endpoint(), message, nonce); err != nil {
		t.Fatal(err)
	}
	got, err := waiter.Wait()
	if err != nil || got.WorkerID != message.WorkerID || got.GuestHi != message.GuestHi {
		t.Fatalf("合法通告没有交付: %+v %v", got, err)
	}
	if err := Announce(ctx, runtime.Endpoint(), message, nonce); err == nil {
		t.Fatal("已经领取的 nonce 不应再次生效")
	}
	other := strings.Repeat("b", 32)
	cancelled, err := runtime.Broker().Expect(ctx, "container-a", other)
	if err != nil {
		t.Fatal(err)
	}
	cancelled.Cancel()
	if err := Announce(ctx, runtime.Endpoint(), message, other); err == nil {
		t.Fatal("取消后的迟到通告不应被接受")
	}
}
