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
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/LukeXeon/rosetta/core/pkg/cache"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/control"
	"golang.org/x/sys/unix"
)

type probe struct {
	peer        string
	performance bool
}

func (p probe) mapping(client *control.Client, input io.Writer, output <-chan string, busy bool) error {
	file, err := os.CreateTemp("/data/local/tmp", "mapping-probe-")
	if err != nil {
		return err
	}
	defer func(original *os.File) {
		_ = os.Remove(original.Name())
		_ = original.Close()
	}(file)
	if _, err = file.WriteString("original-mapping-content"); err != nil {
		return err
	}
	if err = client.DeliverMappingFD(context.Background(), 42, int(file.Fd())); err != nil {
		return err
	}
	// The receiver must own the FD after the sender's original has closed.
	_ = file.Close()
	for _, entry := range []struct {
		id       uint64
		expected string
	}{
		{42, "MAPPING 0 original-mapping-content"}, {42, "MAPPING 9"},
	} {
		if _, err = fmt.Fprintln(input, entry.id); err != nil {
			return err
		}
		select {
		case got := <-output:
			if got != entry.expected {
				return fmt.Errorf("mapping: %q expected %q", got, entry.expected)
			}
		case <-time.After(5 * time.Second):
			return errors.New("mapping consumption timeout")
		}
	}
	file, err = os.Open("/dev/null")
	if err != nil {
		return err
	}
	defer func(original *os.File) { _ = original.Close() }(file)
	if err = client.DeliverMappingFD(context.Background(), 43, int(file.Fd())); err != nil {
		return err
	}
	if _, err = fmt.Fprintln(input, 44); err != nil {
		return err
	}
	select {
	case got := <-output:
		if got != "MAPPING 71" {
			return fmt.Errorf("mapping identity mismatch: %q", got)
		}
	case <-time.After(5 * time.Second):
		return errors.New("mapping mismatch timeout")
	}
	if !busy {
		fmt.Println("PASS mapping_fd ownership positional_read identity consumption")
		return nil
	}
	if err = client.DeliverMappingFD(context.Background(), 45, int(file.Fd())); err != nil {
		return err
	}
	// A second unconsumed delivery must fail and terminate the uncertain chain.
	if !errors.Is(client.DeliverMappingFD(context.Background(), 46, int(file.Fd())), unix.EBUSY) {
		return errors.New("mapping slot accepted a second outstanding FD")
	}
	select {
	case <-client.Done():
	case <-time.After(5 * time.Second):
		return errors.New("mapping failure left connection live")
	}
	fmt.Println("PASS mapping_fd ownership positional_read identity consumption busy closes_chain")
	return nil
}

func (p probe) cacheStress(input io.Writer, output <-chan string) error {
	// Allow the bounded background persistence queue to settle before comparing.
	time.Sleep(50 * time.Millisecond)
	before, err := os.ReadDir("/proc/self/fd")
	if err != nil {
		return err
	}
	if _, err := fmt.Fprintln(input, "STRESS"); err != nil {
		return err
	}
	select {
	case got := <-output:
		if got != "STRESS 64" {
			return fmt.Errorf("cache stress result: %q", got)
		}
	case <-time.After(10 * time.Second):
		return errors.New("cache stress timeout")
	}
	time.Sleep(50 * time.Millisecond)
	after, err := os.ReadDir("/proc/self/fd")
	if err != nil {
		return err
	}
	if len(before) != len(after) {
		return fmt.Errorf("go FD leak: %d -> %d", len(before), len(after))
	}
	fmt.Println("PASS cache stress64 Go_Rust FD_counts_stable")
	return nil
}

func (p probe) rejectWrongCreatorUID() error {
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	server := os.NewFile(uintptr(fds[1]), "control-rejected-server")
	command := exec.Command(p.peer, "3", strconv.Itoa(os.Getuid()+1))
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
	root, err := os.MkdirTemp("/data/local/tmp", "rosetta-cache-interop-")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(root) }()
	store, err := cache.Open(filepath.Join(root, "rosetta.db"), root, "probe-container")
	if err != nil {
		return err
	}
	defer func() { _ = store.Close() }()
	fds, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return err
	}
	server := os.NewFile(uintptr(fds[1]), "control-server")
	defer func() { _ = server.Close() }()
	command := exec.Command(p.peer, "3", strconv.Itoa(os.Getuid()))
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
	client := control.Client{Cache: store, Resources: assets.New()}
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
	if err = p.directory(store, stdin, ready); err != nil {
		return err
	}
	if busy {
		if err = p.mapping(&client, stdin, ready, true); err != nil {
			return err
		}
		_ = command.Wait()
		return nil
	}
	if err = p.cacheStress(stdin, ready); err != nil {
		return err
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

func (p probe) directory(store *cache.Store, input io.Writer, output <-chan string) error {
	file, err := os.CreateTemp("/data/local/tmp", "cache-updates-")
	if err != nil {
		return err
	}
	defer func() { _ = file.Close(); _ = os.Remove(file.Name()) }()
	if _, err = file.WriteString("data"); err != nil {
		return err
	}
	statuses, err := store.Store([]cache.StorageEntry{{Group: "updates", Key: "one", Length: 4},
		{Group: "updates", Key: "two", Length: 4}}, file)
	if err != nil || len(statuses) != 2 || statuses[0] != 0 || statuses[1] != 0 {
		return fmt.Errorf("directory Store: %v %v", statuses, err)
	}
	for _, key := range []string{"one", "two"} {
		if err := p.directoryEntry(store, input, output, key, true); err != nil {
			return err
		}
	}
	if _, err = store.Remove([]cache.Key{{Group: "updates", Key: "one"}}); err != nil {
		return err
	}
	if err = p.directoryEntry(store, input, output, "one", false); err != nil {
		return err
	}
	if err = p.directoryEntry(store, input, output, "two", true); err != nil {
		return err
	}
	if _, err = store.Remove([]cache.Key{{Group: "updates", Key: "two"}}); err != nil {
		return err
	}
	fmt.Println("PASS cache_updated same_executor_object incremental_add_remove without_Load")
	return nil
}
func (p probe) directoryEntry(store *cache.Store, input io.Writer, output <-chan string, key string, expected bool) error {
	want := store.Ledger().Revision
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		if _, err := fmt.Fprintln(input, "LEDGER updates "+key); err != nil {
			return err
		}
		select {
		case reply := <-output:
			var revision uint64
			var available, present bool
			if _, err := fmt.Sscanf(reply, "LEDGER %d %t %t", &revision, &available, &present); err != nil {
				return err
			}
			if revision >= want && available && present == expected {
				return nil
			}
		case <-time.After(time.Until(deadline)):
			return errors.New("directory update timeout")
		}
		time.Sleep(time.Millisecond)
	}
	return errors.New("directory change never reached local ledger")
}
