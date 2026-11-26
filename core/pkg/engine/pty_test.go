package engine

import (
	"io"
	"os"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/containerd/containerd/v2/core/runtime"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
)

func TestTerminalIOResizeEchoAndControlSignals(t *testing.T) {
	// Use anonymous pipes rather than mkfifo because adb shell's SELinux
	// domain cannot create FIFOs under /data/local/tmp.
	stdinReader, stdinWriter, err := os.Pipe()
	if err != nil {
		t.Fatalf("stdin pipe: %v", err)
	}
	defer func() { _ = stdinWriter.Close() }()
	stdoutReader, stdoutWriter, err := os.Pipe()
	if err != nil {
		_ = stdinReader.Close()
		t.Fatalf("stdout pipe: %v", err)
	}
	defer func() { _ = stdoutReader.Close() }()

	pty, slaves, err := allocateTerminal(stdinReader, stdoutWriter, &specs.Box{Width: 100, Height: 30})
	if err != nil {
		_ = stdinReader.Close()
		_ = stdoutWriter.Close()
		t.Fatalf("allocateTerminal: %v", err)
	}
	defer pty.close()
	defer func() { closeAll(slaves) }()

	ws, err := unix.IoctlGetWinsize(slaves[0], unix.TIOCGWINSZ)
	if err != nil {
		t.Fatalf("TIOCGWINSZ initial: %v", err)
	}
	if ws.Col != 100 || ws.Row != 30 {
		t.Fatalf("initial winsize = %dx%d, want 100x30", ws.Col, ws.Row)
	}

	if err := pty.resize(runtime.ConsoleSize{Width: 132, Height: 43}); err != nil {
		t.Fatalf("resize: %v", err)
	}
	ws, err = unix.IoctlGetWinsize(slaves[0], unix.TIOCGWINSZ)
	if err != nil {
		t.Fatalf("TIOCGWINSZ resized: %v", err)
	}
	if ws.Col != 132 || ws.Row != 43 {
		t.Fatalf("resized winsize = %dx%d, want 132x43", ws.Col, ws.Row)
	}

	gotSignals := make(chan int32, 4)
	pty.start(func(sig int32) error {
		gotSignals <- sig
		return nil
	})

	// Cooked mode (ISIG enabled by default): Ctrl-C and Ctrl-Z forward signals.
	if _, err := stdinWriter.Write([]byte{0x03, 0x1a}); err != nil {
		t.Fatalf("write control bytes: %v", err)
	}
	var received []int32
	for range 2 {
		select {
		case sig := <-gotSignals:
			received = append(received, sig)
		case <-time.After(5 * time.Second):
			t.Fatalf("timed out waiting for control signals, got %v", received)
		}
	}
	want := []int32{int32(unix.SIGINT), int32(unix.SIGTSTP)}
	if !slices.Equal(received, want) {
		t.Fatalf("signals = %v, want %v", received, want)
	}

	// Raw mode (ISIG disabled): Ctrl-C passes through as data without signaling.
	termios, err := unix.IoctlGetTermios(slaves[0], unix.TCGETS)
	if err != nil {
		t.Fatalf("TCGETS: %v", err)
	}
	termios.Lflag &^= unix.ISIG | unix.ICANON | unix.ECHO
	if err := unix.IoctlSetTermios(slaves[0], unix.TCSETS, termios); err != nil {
		t.Fatalf("TCSETS: %v", err)
	}
	if _, err := stdinWriter.Write([]byte{0x03}); err != nil {
		t.Fatalf("write raw Ctrl-C: %v", err)
	}
	buf := make([]byte, 1)
	if _, err := unix.Read(slaves[0], buf); err != nil || buf[0] != 0x03 {
		t.Fatalf("slave read raw Ctrl-C = (%x, %v), want (0x03, nil)", buf[0], err)
	}
	select {
	case sig := <-gotSignals:
		t.Fatalf("unexpected signal %d in raw mode", sig)
	default:
	}

	// Slave output drains to stdout and reaches EOF after all slaves close.
	if _, err := unix.Write(slaves[0], []byte("hello-pty\n")); err != nil {
		t.Fatalf("write slave: %v", err)
	}
	closeAll(slaves)
	slaves = nil

	out, err := io.ReadAll(stdoutReader)
	if err != nil {
		t.Fatalf("read stdout: %v", err)
	}
	if !strings.Contains(string(out), "hello-pty") {
		t.Fatalf("stdout = %q, want substring hello-pty", string(out))
	}
	pty.waitAndClose()
}
