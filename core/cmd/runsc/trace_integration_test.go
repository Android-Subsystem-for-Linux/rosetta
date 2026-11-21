package main

import (
	"context"
	"encoding/binary"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"
	"time"

	"google.golang.org/protobuf/proto"
	pointspb "gvisor.dev/gvisor/pkg/sentry/seccheck/points/points_go_proto"
)

func TestAndroidTrace(t *testing.T) {
	f := newAndroidFixture(t)
	command := f.command(t, []string{"sleep", "120"})
	id := command.Args[len(command.Args)-1]
	f.cleanupContainer(t, id)
	command.Args = slices.Insert(command.Args, len(command.Args)-1, "--detach")
	startCLI(t, command).success(t)

	const point = "syscall/sysno/64/enter" // ARM64 write.
	if got := f.controlOutput(t, "trace", "metadata", id); !strings.Contains(got, point) {
		t.Fatalf("Sentry did not report the trace point %q", point)
	}
	config := filepath.Join(t.TempDir(), "trace.json")
	data := []byte(`{"name":"Default","points":[{"name":"` + point + `"}],"sinks":[{"name":"remote"}]}`)
	if err := os.WriteFile(config, data, 0o600); err != nil {
		t.Fatal(err)
	}
	f.controlOutput(t, "trace", "create", "--config", config, id)
	f.controlOutput(t, "exec", id, "/bin/busybox", "dd", "if=/dev/zero", "of=/dev/null", "bs=1", "count=4096")
	sessions := f.controlOutput(t, "trace", "list", id)
	if !regexp.MustCompile(`Sink: "remote", dropped: [1-9][0-9]*`).MatchString(sessions) {
		t.Fatalf("expected upstream drop accounting after filling the socket: %s", sessions)
	}

	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	stream := exec.CommandContext(ctx, f.binary, "--device", f.bridge.serial, "trace", "stream", id)
	packets, err := stream.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	stream.Stderr = os.Stderr
	if err := stream.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() {
		if stream.ProcessState == nil {
			_ = stream.Process.Signal(os.Interrupt)
			_ = stream.Wait()
		}
	}()
	var size uint32
	if err := binary.Read(packets, binary.LittleEndian, &size); err != nil || size < 8 || size > 1<<20 {
		t.Fatalf("trace packet size %d: %v", size, err)
	}
	packet := make([]byte, size)
	if _, err := io.ReadFull(packets, packet); err != nil {
		t.Fatal(err)
	}
	header := binary.LittleEndian.Uint16(packet)
	kind := pointspb.MessageType(binary.LittleEndian.Uint16(packet[2:]))
	if header != 8 || kind != pointspb.MessageType_MESSAGE_SYSCALL_RAW {
		t.Fatalf("unexpected upstream trace header: %x", packet[:8])
	}
	event := new(pointspb.Syscall)
	if err := proto.Unmarshal(packet[header:], event); err != nil || event.GetSysno() != 64 {
		t.Fatalf("decode ARM64 write event: event=%v err=%v", event, err)
	}
	f.controlOutput(t, "trace", "delete", "--name", "Default", id)
	if _, err := io.Copy(io.Discard, packets); err != nil {
		t.Fatal(err)
	}
	if err := stream.Wait(); err != nil {
		t.Fatalf("trace delete did not finish the stream: %v", err)
	}
	if got := f.controlOutput(t, "trace", "list", id); strings.Contains(got, `"Default"`) {
		t.Fatalf("trace session was retained after deletion: %q", got)
	}
}
