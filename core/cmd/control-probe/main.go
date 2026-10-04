// 专用 Go↔Rust socketpair 检查,不启动 dbus-daemon,不属于 baseline。
package main

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/workers/control"
	"golang.org/x/sys/unix"
)

type probe struct{ peer string }

func (p probe) rejectWrongCreatorUID() error {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	server := os.NewFile(uintptr(fds[1]), "control-rejected-server")
	command := exec.Command(p.peer, "3", strconv.Itoa(os.Getuid()+1))
	command.ExtraFiles = []*os.File{server}
	if err = command.Start(); err != nil {
		server.Close()
		unix.Close(fds[0])
		return err
	}
	server.Close()
	defer command.Process.Kill()
	var client control.Client
	err = client.OpenFD(fds[0])
	client.Close()
	_ = command.Wait()
	if err == nil {
		return errors.New("wrong trusted UID accepted")
	}
	return nil
}

func (p probe) run() error {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	server := os.NewFile(uintptr(fds[1]), "control-server")
	defer server.Close()
	command := exec.Command(p.peer, "3", strconv.Itoa(os.Getuid()))
	command.ExtraFiles = []*os.File{server}
	command.Stderr = os.Stderr
	stdout, err := command.StdoutPipe()
	if err != nil {
		unix.Close(fds[0])
		return err
	}
	if err = command.Start(); err != nil {
		unix.Close(fds[0])
		return err
	}
	defer command.Process.Kill()
	server.Close()
	var client control.Client
	if err = client.OpenFD(fds[0]); err != nil {
		return err
	}
	defer client.Close()
	ready := make(chan string, 1)
	go func() {
		scanner := bufio.NewScanner(stdout)
		if scanner.Scan() {
			ready <- scanner.Text()
		} else {
			ready <- ""
		}
	}()
	var line string
	select {
	case line = <-ready:
	case <-time.After(10 * time.Second):
		return errors.New("peer readiness timeout")
	}
	var pid, tid int32
	if _, err = fmt.Sscanf(line, "READY %d %d", &pid, &tid); err != nil {
		return fmt.Errorf("peer reply %q: %w", line, err)
	}
	if pid != int32(command.Process.Pid) || tid <= 0 {
		return errors.New("peer PID/TID differs")
	}
	for _, entry := range []struct {
		tgid, tid, signo int32
		expected         error
	}{
		{pid, tid, 0, nil}, {pid, tid, int32(unix.SIGCHLD), nil},
		{pid, 2147483647, 0, unix.ESRCH}, {pid + 1, tid, 0, unix.EINVAL}, {pid, tid, 65, unix.EINVAL},
	} {
		got := client.Tgkill(context.Background(), entry.tgid, entry.tid, entry.signo)
		if !errors.Is(got, entry.expected) {
			return fmt.Errorf("tgkill(%d,%d,%d)=%v expected %v", entry.tgid, entry.tid, entry.signo, got, entry.expected)
		}
	}
	failures := make(chan error, 64)
	var group sync.WaitGroup
	for index := 0; index < 64; index++ {
		group.Add(1)
		go func(index int) {
			defer group.Done()
			signal := int32(0)
			var expected error
			if index%2 != 0 {
				signal = 65
				expected = unix.EINVAL
			}
			got := client.Tgkill(context.Background(), pid, tid, signal)
			if !errors.Is(got, expected) {
				failures <- fmt.Errorf("concurrent result %d: %v", index, got)
			}
		}(index)
	}
	group.Wait()
	close(failures)
	for err := range failures {
		return err
	}
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	if !errors.Is(client.Tgkill(cancelled, pid, tid, 0), context.Canceled) {
		return errors.New("cancelled request accepted")
	}
	if err = command.Process.Kill(); err != nil {
		return err
	}
	_ = command.Wait()
	if client.Tgkill(context.Background(), pid, tid, 0) == nil {
		return errors.New("disconnect treated as success")
	}
	fmt.Println("PASS EXTERNAL raw_tgkill errno concurrent64 cancellation disconnect", pid, tid)
	if err := p.rejectWrongCreatorUID(); err != nil {
		return err
	}
	fmt.Println("PASS wrong_creator_uid rejected")
	return nil
}

func main() {
	peer := "/data/local/tmp/rosetta-control-peer"
	if len(os.Args) > 1 {
		peer = os.Args[1]
	}
	if err := (probe{peer: strings.TrimSpace(peer)}).run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
