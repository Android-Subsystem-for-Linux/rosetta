//go:build android && arm64 && cgo

package logcat

import (
	"bufio"
	"bytes"
	"errors"
	"io"
	"log"
	"os"
	"strings"
	"sync"

	"golang.org/x/sys/unix"
)

const maxStdioLineBytes = 1024

var redirectStdioOnce sync.Once

// RedirectStdio redirects the standard log package, stdout, and stderr to
// Android logcat under the "GoLog" tag. It is safe to call multiple times;
// redirection happens only once per process.
func RedirectStdio() {
	redirectStdioOnce.Do(func() {
		logger := New("GoLog")
		log.SetOutput(infoLogWriter{logger: logger})
		log.SetFlags(log.Flags() &^ log.LstdFlags)

		logger.redirectFD(os.Stdout, Info)
		logger.redirectFD(os.Stderr, Error)
	})
}

type infoLogWriter struct {
	logger *Logger
}

func (w infoLogWriter) Write(p []byte) (int, error) {
	w.logger.Write(Info, strings.TrimSuffix(string(p), "\n"))
	return len(p), nil
}

func (l *Logger) redirectFD(target *os.File, priority int32) {
	var fds [2]int
	if err := unix.Pipe2(fds[:], unix.O_CLOEXEC); err != nil {
		l.Write(Error, "pipe2 failed: "+err.Error())
		return
	}
	rfd, wfd := fds[0], fds[1]
	// Dup3 without O_CLOEXEC ensures fd 1/2 remain inheritable while the pipe
	// read end stays close-on-exec.
	if err := unix.Dup3(wfd, int(target.Fd()), 0); err != nil {
		_ = unix.Close(rfd)
		_ = unix.Close(wfd)
		l.Write(Error, "dup3 failed: "+err.Error())
		return
	}
	_ = unix.Close(wfd)
	go l.drainLines(os.NewFile(uintptr(rfd), target.Name()), priority)
}

func (l *Logger) drainLines(r *os.File, priority int32) {
	defer func() { _ = r.Close() }()

	br := bufio.NewReaderSize(r, maxStdioLineBytes)
	var overflowed bool
	for {
		line, err := br.ReadSlice('\n')
		trimmed := bytes.TrimSuffix(line, []byte{'\n'})
		if len(trimmed) > 0 || (len(line) > 0 && !overflowed) {
			l.Write(priority, string(trimmed))
		}
		if errors.Is(err, bufio.ErrBufferFull) {
			overflowed = true
			continue
		}
		overflowed = false
		if err == nil {
			continue
		}
		if !errors.Is(err, io.EOF) {
			l.Write(Error, "stdio read failed: "+err.Error())
		}
		return
	}
}
