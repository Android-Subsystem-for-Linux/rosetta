package engine

import (
	"errors"
	"fmt"
	"io"
	"math"
	"os"
	"sync"
	"time"

	"github.com/containerd/containerd/v2/core/runtime"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
)

const ptyDrainTimeout = 5 * time.Second

// terminalIO owns the host PTY master and the dockerd stdio FIFOs of a task or
// exec process started with Terminal=true. The Sentry imports the PTY slave as
// guest FDs 0-2, so guest termios and TIOCGWINSZ work against the real PTY;
// because the Sentry is a shared Android Service process and never becomes the
// host controlling process of the slave, this bridge forwards ISIG control
// characters and ResizePty SIGWINCH to the guest foreground process group.
type terminalIO struct {
	master *os.File
	stdin  *os.File
	stdout *os.File

	mu         sync.Mutex
	started    bool
	outputDone chan struct{}
	inputDone  chan struct{}

	stdinOnce sync.Once
	filesOnce sync.Once
}

// openTerminal allocates a host PTY and opens the task's stdio FIFOs. It
// returns three distinct slave FDs for stdin/stdout/stderr because EngineService
// adopts and closes each FD independently.
func openTerminal(stdio runtime.IO, size *specs.Box) (*terminalIO, []int, error) {
	stdoutPath := stdio.Stdout
	if stdoutPath == "" {
		stdoutPath = os.DevNull
	}
	stdout, err := openNonblockFile(stdoutPath, unix.O_WRONLY)
	if err != nil {
		return nil, nil, fmt.Errorf("opening terminal stdout %s: %w", stdoutPath, err)
	}
	var stdin *os.File
	if stdio.Stdin != "" {
		stdin, err = openNonblockFile(stdio.Stdin, unix.O_RDONLY)
		if err != nil {
			_ = stdout.Close()
			return nil, nil, fmt.Errorf("opening terminal stdin %s: %w", stdio.Stdin, err)
		}
	}
	pty, slaves, err := allocateTerminal(stdin, stdout, size)
	if err != nil {
		if stdin != nil {
			_ = stdin.Close()
		}
		_ = stdout.Close()
		return nil, nil, err
	}
	return pty, slaves, nil
}

func allocateTerminal(stdin, stdout *os.File, size *specs.Box) (*terminalIO, []int, error) {
	masterFD, err := unix.Open("/dev/ptmx", unix.O_RDWR|unix.O_NOCTTY|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, nil, fmt.Errorf("opening /dev/ptmx: %w", err)
	}
	var openedFDs []int
	closeOpened := func() {
		for _, fd := range openedFDs {
			_ = unix.Close(fd)
		}
	}
	openedFDs = append(openedFDs, masterFD)

	if err := unix.IoctlSetPointerInt(masterFD, unix.TIOCSPTLCK, 0); err != nil {
		closeOpened()
		return nil, nil, fmt.Errorf("unlocking pty: %w", err)
	}
	ptyNum, err := unix.IoctlGetUint32(masterFD, unix.TIOCGPTN)
	if err != nil {
		closeOpened()
		return nil, nil, fmt.Errorf("querying pty number: %w", err)
	}
	slavePath := fmt.Sprintf("/dev/pts/%d", ptyNum)
	slave0, err := unix.Open(slavePath, unix.O_RDWR|unix.O_NOCTTY|unix.O_CLOEXEC, 0)
	if err != nil {
		closeOpened()
		return nil, nil, fmt.Errorf("opening pty slave %s: %w", slavePath, err)
	}
	openedFDs = append(openedFDs, slave0)

	if size != nil && (size.Width > 0 || size.Height > 0) {
		if err := setWinsize(masterFD, uint64(size.Width), uint64(size.Height)); err != nil {
			closeOpened()
			return nil, nil, fmt.Errorf("setting initial pty size: %w", err)
		}
	}

	slave1, err := unix.FcntlInt(uintptr(slave0), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		closeOpened()
		return nil, nil, fmt.Errorf("duplicating pty slave: %w", err)
	}
	openedFDs = append(openedFDs, slave1)
	slave2, err := unix.FcntlInt(uintptr(slave0), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		closeOpened()
		return nil, nil, fmt.Errorf("duplicating pty slave: %w", err)
	}
	openedFDs = append(openedFDs, slave2)

	if err := unix.SetNonblock(masterFD, true); err != nil {
		closeOpened()
		return nil, nil, fmt.Errorf("setting pty master nonblocking: %w", err)
	}

	pty := &terminalIO{
		master:     os.NewFile(uintptr(masterFD), "pty-master"),
		stdin:      stdin,
		stdout:     stdout,
		outputDone: make(chan struct{}),
		inputDone:  make(chan struct{}),
	}
	return pty, []int{slave0, slave1, slave2}, nil
}

// openNonblockFile opens path blocking until a FIFO peer connects, then
// switches the FD to non-blocking so os.File uses the Go runtime poller and
// Close unblocks concurrent Read/Write calls.
func openNonblockFile(path string, flag int) (*os.File, error) {
	fd, err := unix.Open(path, flag|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	if err := unix.SetNonblock(fd, true); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	return os.NewFile(uintptr(fd), path), nil
}

func setWinsize(fd int, width, height uint64) error {
	if width > math.MaxUint16 || height > math.MaxUint16 {
		return fmt.Errorf("terminal size %dx%d exceeds uint16", width, height)
	}
	ws := unix.Winsize{Row: uint16(height), Col: uint16(width)}
	return unix.IoctlSetWinsize(fd, unix.TIOCSWINSZ, &ws)
}

// start begins copying between the PTY master and dockerd's stdio FIFOs.
func (p *terminalIO) start(signalForeground func(int32) error) {
	p.mu.Lock()
	if p.started {
		p.mu.Unlock()
		return
	}
	p.started = true
	p.mu.Unlock()

	go func() {
		defer close(p.outputDone)
		_, _ = io.Copy(p.stdout, p.master)
		// Once the slave closes (EIO) or dockerd closes stdout, stop both sides
		// so dockerd observes stdout EOF and the stdin reader unblocks.
		p.closeFiles()
	}()

	if p.stdin == nil {
		close(p.inputDone)
		return
	}
	go func() {
		defer close(p.inputDone)
		p.copyInput(signalForeground)
		// Only close stdin on input EOF: the guest may still flush output.
		p.closeStdin()
	}()
}

func (p *terminalIO) copyInput(signalForeground func(int32) error) {
	buf := make([]byte, 4096)
	for {
		n, err := p.stdin.Read(buf)
		if n > 0 {
			chunk := buf[:n]
			signals := p.controlSignals(chunk)
			if _, werr := p.master.Write(chunk); werr != nil {
				return
			}
			for _, sig := range signals {
				// The process may exit before the signal arrives; input has
				// already been written to the PTY.
				_ = signalForeground(sig)
			}
		}
		if err != nil {
			return
		}
	}
}

// controlSignals inspects the live slave termios on the PTY master and returns
// the foreground signals corresponding to any ISIG control bytes in chunk.
func (p *terminalIO) controlSignals(chunk []byte) []int32 {
	var termios *unix.Termios
	var ioctlErr error
	if err := p.withMasterFD(func(fd int) {
		termios, ioctlErr = unix.IoctlGetTermios(fd, unix.TCGETS)
	}); err != nil || ioctlErr != nil || termios.Lflag&unix.ISIG == 0 {
		return nil
	}
	intr := termios.Cc[unix.VINTR]
	quit := termios.Cc[unix.VQUIT]
	susp := termios.Cc[unix.VSUSP]
	var signals []int32
	for _, b := range chunk {
		if b == 0 {
			continue
		}
		switch b {
		case intr:
			signals = append(signals, int32(unix.SIGINT))
		case quit:
			signals = append(signals, int32(unix.SIGQUIT))
		case susp:
			signals = append(signals, int32(unix.SIGTSTP))
		}
	}
	return signals
}

func (p *terminalIO) withMasterFD(fn func(fd int)) error {
	raw, err := p.master.SyscallConn()
	if err != nil {
		return err
	}
	return raw.Control(func(fd uintptr) {
		fn(int(fd))
	})
}

func (p *terminalIO) resize(size runtime.ConsoleSize) error {
	var ioctlErr error
	if err := p.withMasterFD(func(fd int) {
		ioctlErr = setWinsize(fd, uint64(size.Width), uint64(size.Height))
	}); err != nil {
		if errors.Is(err, os.ErrClosed) {
			return nil
		}
		return err
	}
	return ioctlErr
}

func (p *terminalIO) closeStdin() {
	if p.stdin == nil {
		return
	}
	p.stdinOnce.Do(func() {
		_ = p.stdin.Close()
	})
}

func (p *terminalIO) closeFiles() {
	p.closeStdin()
	p.filesOnce.Do(func() {
		_ = p.master.Close()
		_ = p.stdout.Close()
	})
}

// close immediately releases all FDs and waits for any started copy goroutines.
func (p *terminalIO) close() {
	p.mu.Lock()
	started := p.started
	p.mu.Unlock()
	p.closeFiles()
	if started {
		<-p.outputDone
		<-p.inputDone
	}
}

// waitAndClose waits briefly for output already buffered in the PTY to flush to
// dockerd's stdout FIFO, then closes everything and waits for copy goroutines.
func (p *terminalIO) waitAndClose() {
	p.mu.Lock()
	started := p.started
	p.mu.Unlock()
	if !started {
		p.closeFiles()
		return
	}
	p.closeStdin()
	timer := time.NewTimer(ptyDrainTimeout)
	select {
	case <-p.outputDone:
		timer.Stop()
	case <-timer.C:
	}
	p.closeFiles()
	<-p.outputDone
	<-p.inputDone
}
