// 专用 Go↔Rust socketpair 检查,不启动 dbus-daemon,不属于 baseline。
package main

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/LukeXeon/rosetta/core/pkg/hosted/control"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/files"
	"golang.org/x/sys/unix"
)

type probe struct {
	peer        string
	performance bool
}

func (p probe) mappingReply(input io.Writer, output <-chan string, command, expected string) error {
	if _, err := fmt.Fprintln(input, command); err != nil {
		return err
	}
	select {
	case got := <-output:
		if got != expected {
			return fmt.Errorf("mapping: %q expected %q", got, expected)
		}
	case <-time.After(5 * time.Second):
		return errors.New("mapping reply timeout")
	}
	return nil
}

func (p probe) mapping(client *control.Client, input io.Writer, output <-chan string, outOfSync bool) error {
	file, err := os.CreateTemp("/data/local/tmp", "mapping-probe-")
	if err != nil {
		return err
	}
	defer func() { _ = os.Remove(file.Name()); _ = file.Close() }()
	if _, err = file.WriteString("original-mapping-content"); err != nil {
		return err
	}
	first := &files.Update{BaseRevision: 0, Revision: 1,
		Descriptors: []files.DescriptorImport{{ID: 1, FDIndex: 0}},
		Upsert:      []files.Binding{{SourceFD: 42, DescriptorID: 1}}, Files: []*os.File{file}}
	if _, err = client.FilesUpdated(context.Background(), first); err != nil {
		return err
	}
	_ = file.Close()
	// Repeated maps use the same owned receiver FD after the sender has closed.
	for range 2 {
		if err = p.mappingReply(input, output, "42", "MAPPING 0 original-mapping-content"); err != nil {
			return err
		}
	}
	ro, err := os.Open(file.Name())
	if err != nil {
		return err
	}
	defer func() { _ = ro.Close() }()
	rw, err := os.OpenFile(file.Name(), os.O_RDWR, 0)
	if err != nil {
		return err
	}
	defer func() { _ = rw.Close() }()
	second := &files.Update{BaseRevision: 1, Revision: 2,
		Descriptors: []files.DescriptorImport{{ID: 2, FDIndex: 0}},
		Upsert:      []files.Binding{{SourceFD: 43, DescriptorID: 2}}, Files: []*os.File{ro}}
	for range 2 {
		// Replaying the same batch closes its duplicate FD without importing it twice.
		if _, err = client.FilesUpdated(context.Background(), second); err != nil {
			return err
		}
	}
	if err = p.mappingReply(input, output, "COUNT", "COUNT 2"); err != nil {
		return err
	}
	if err = p.mappingReply(input, output, "WRITE 43", "WRITE 9"); err != nil {
		return err
	}
	if err = unix.Dup3(int(rw.Fd()), int(ro.Fd()), unix.O_CLOEXEC); err != nil {
		return err
	}
	upgrade := &files.Update{BaseRevision: 2, Revision: 3,
		Descriptors: []files.DescriptorImport{{ID: 3, FDIndex: 0}},
		Upsert:      []files.Binding{{SourceFD: 43, DescriptorID: 3}, {SourceFD: 44, DescriptorID: 2}},
		Files:       []*os.File{ro}}
	if _, err = client.FilesUpdated(context.Background(), upgrade); err != nil {
		return err
	}
	if err = p.mappingReply(input, output, "WRITE 43", "WRITE 0"); err != nil {
		return err
	}
	if err = p.mappingReply(input, output, "WRITE 44", "WRITE 9"); err != nil {
		return err
	}
	if err = p.mappingReply(input, output, "HOLD 42", "HELD"); err != nil {
		return err
	}
	retire := &files.Update{BaseRevision: 3, Revision: 4, Removed: []uint64{42, 44}, Retired: []uint64{1, 2}}
	if _, err = client.FilesUpdated(context.Background(), retire); err != nil {
		return err
	}
	if err = p.mappingReply(input, output, "42", "MAPPING 9"); err != nil {
		return err
	}
	if err = p.mappingReply(input, output, "HELD", "MAPPING 0 original-mapping-content"); err != nil {
		return err
	}
	if err = p.mappingReply(input, output, "DROP", "DROPPED"); err != nil {
		return err
	}
	if err = p.mappingReply(input, output, "COUNT", "COUNT 1"); err != nil {
		return err
	}
	if outOfSync {
		bad := &files.Update{BaseRevision: 99, Revision: 100}
		if _, err = client.FilesUpdated(context.Background(), bad); err == nil {
			return errors.New("out-of-sync batch was accepted")
		}
		select {
		case <-client.Done():
		case <-time.After(5 * time.Second):
			return errors.New("mapping failure left control connection live")
		}
	}
	fmt.Println("PASS files_updated resident_reuse permissions duplicate_frame last_reference retirement out_of_sync")
	return nil
}

func (p probe) rejectWrongCreatorUID(dataDir string) error {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	server := os.NewFile(uintptr(fds[1]), "control-rejected-server")
	command := exec.Command(p.peer, "3", strconv.Itoa(os.Getuid()+1), dataDir)
	command.ExtraFiles = []*os.File{server}
	if err = command.Start(); err != nil {
		_ = server.Close()
		_ = unix.Close(fds[0])
		return err
	}
	_ = server.Close()
	defer func() { _ = command.Process.Kill() }()
	var client control.Client
	err = client.OpenFD(fds[0])
	_ = client.Close()
	_ = command.Wait()
	if err == nil {
		return errors.New("wrong trusted UID accepted")
	}
	return nil
}

func (p probe) run(busy bool) error {
	root, err := os.MkdirTemp("/data/local/tmp", "rosetta-file-cache-interop-")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(root) }()
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	server := os.NewFile(uintptr(fds[1]), "control-server")
	defer func() { _ = server.Close() }()
	command := exec.Command(p.peer, "3", strconv.Itoa(os.Getuid()), root)
	if p.performance {
		command.Args = append(command.Args, "performance")
	}
	command.ExtraFiles = []*os.File{server}
	command.Stderr = os.Stderr
	stdin, err := command.StdinPipe()
	if err != nil {
		_ = unix.Close(fds[0])
		return err
	}
	stdout, err := command.StdoutPipe()
	if err != nil {
		_ = unix.Close(fds[0])
		return err
	}
	if err = command.Start(); err != nil {
		_ = unix.Close(fds[0])
		return err
	}
	defer func() { _ = command.Process.Kill() }()
	_ = server.Close()
	client := control.Client{}
	if err = client.OpenFD(fds[0]); err != nil {
		return err
	}
	defer func() { _ = client.Close() }()
	ready := make(chan string, 1)
	go func() {
		scanner := bufio.NewScanner(stdout)
		for scanner.Scan() {
			ready <- scanner.Text()
		}
		close(ready)
	}()
	var line string
	readiness := 10 * time.Second
	if p.performance {
		readiness = 90 * time.Second
	}
	select {
	case line = <-ready:
	case <-time.After(readiness):
		return errors.New("peer readiness timeout")
	}
	var pid, tid int32
	if _, err = fmt.Sscanf(line, "READY %d %d", &pid, &tid); err != nil {
		return fmt.Errorf("peer reply %q: %w", line, err)
	}
	if pid != int32(command.Process.Pid) || tid <= 0 {
		return errors.New("peer PID/TID differs")
	}
	if busy {
		if err = p.mapping(&client, stdin, ready, true); err != nil {
			return err
		}
		_ = command.Wait()
		return nil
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
	if err = p.mapping(&client, stdin, ready, false); err != nil {
		return err
	}
	if err = command.Process.Kill(); err != nil {
		return err
	}
	_ = command.Wait()
	select {
	case <-client.Done():
	case <-time.After(5 * time.Second):
		return errors.New("peer death did not close the connection")
	}
	if client.Tgkill(context.Background(), pid, tid, 0) == nil {
		return errors.New("disconnect treated as success")
	}
	fmt.Println("PASS EXTERNAL raw_tgkill errno concurrent64 cancellation disconnect", pid, tid)
	if err := p.rejectWrongCreatorUID(root); err != nil {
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
	performance := len(os.Args) > 2 && os.Args[2] == "performance"
	for _, busy := range []bool{false, true} {
		if performance && busy {
			continue
		}
		if err := (probe{peer: strings.TrimSpace(peer), performance: performance}).run(busy); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
	}
}
