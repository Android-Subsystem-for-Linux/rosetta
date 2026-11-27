// 专用 Go↔Rust socketpair 检查,不启动 dbus-daemon,不属于 baseline。
package main

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/control"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/files"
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
	usage, err := client.WaitInitialPressure(context.Background())
	if err != nil {
		return err
	}
	if usage.OpenCount == 0 || usage.OpenCount >= usage.SoftLimit {
		return fmt.Errorf("unexpected native FD headroom: %v", usage)
	}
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
	if outOfSync {
		if _, err := client.WaitInitialPressure(context.Background()); err == nil {
			return errors.New("closed connection returned pressure")
		}
	} else if err := p.pressure(client, input, output, usage); err != nil {
		return err
	}
	fmt.Println("PASS resource_pressure files_updated resident_reuse permissions duplicate_frame last_reference retirement out_of_sync")
	return nil
}

// This mutex represents the mapping owner: notification receipt must complete
// even while it is held and FilesUpdated is performing the opposite RPC.
func (p probe) pressure(client *control.Client, input io.Writer, output <-chan string, initial *control.Pressure) error {
	var mappingMu sync.Mutex
	mappingMu.Lock()
	defer mappingMu.Unlock()
	// The old FilesUpdated transport deadline has expired before the next push.
	time.Sleep(6 * time.Second)
	if pressure := client.TakePressure(); pressure != nil {
		return fmt.Errorf("stable process sent unsolicited periodic pressure: %v", pressure)
	}
	wait := func(accept func(*control.Pressure) bool) (*control.Pressure, error) {
		timer := time.NewTimer(45 * time.Second)
		defer timer.Stop()
		for {
			if pressure := client.TakePressure(); pressure != nil && accept(pressure) {
				return pressure, nil
			}
			select {
			case <-client.PressureChanged():
			case <-client.Done():
				return nil, errors.New("pressure connection closed")
			case <-timer.C:
				return nil, errors.New("pressure change was not pushed")
			}
		}
	}
	started := time.Now()
	if err := p.mappingReply(input, output, "LIMIT 512", "LIMITED"); err != nil {
		return err
	}
	limited, err := wait(func(frame *control.Pressure) bool { return frame.SoftLimit == 512 })
	if err != nil {
		return err
	}
	limitDelay := time.Since(started).Nanoseconds()
	// A burst of descriptor opens outside FilesUpdated is detected locally.
	started = time.Now()
	if err := p.mappingReply(input, output, "FDS 128", "FDS 128"); err != nil {
		return err
	}
	_, err = wait(func(frame *control.Pressure) bool {
		return frame.OpenCount >= limited.OpenCount+128
	})
	if err != nil {
		return err
	}
	burstDelay := time.Since(started).Nanoseconds()
	started = time.Now()
	if err := p.mappingReply(input, output, "FILL", "FILLED"); err != nil {
		return err
	}
	full, err := wait(func(frame *control.Pressure) bool { return frame.OpenCount >= frame.SoftLimit })
	if err != nil {
		return err
	}
	fullDelay := time.Since(started).Nanoseconds()
	// No descriptor is needed for an empty control update at EMFILE. Both the
	// reverse receipt and the forward reply must complete with mappingMu held.
	if _, err := client.FilesUpdated(context.Background(), &files.Update{BaseRevision: 4, Revision: 5}); err != nil {
		return err
	}
	if err := p.mappingReply(input, output, "LIMIT 0", "LIMITED"); err != nil {
		return err
	}
	if _, err := wait(func(frame *control.Pressure) bool { return frame.SoftLimit == 0 }); err != nil {
		return err
	}
	started = time.Now()
	if err := p.mappingReply(input, output, "RESTORE", "RESTORED"); err != nil {
		return err
	}
	_, err = wait(func(frame *control.Pressure) bool {
		return frame.SoftLimit == initial.SoftLimit && frame.OpenCount < full.OpenCount
	})
	if err != nil {
		return err
	}
	encoded, err := json.Marshal(map[string]any{"limit_ns": limitDelay, "external_burst_ns": burstDelay,
		"full_ns": fullDelay, "recovery_ns": time.Since(started).Nanoseconds(), "soft_limit": full.SoftLimit,
		"full_open_count": full.OpenCount, "reserve": full.Reserve})
	if err != nil {
		return err
	}
	fmt.Printf("PRESSURE_PUSH %s\n", encoded)
	fmt.Println("PASS pressure_push idle_no_rpc external_fd_burst EMFILE zero_limit recovery duplex_no_mapping_lock")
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
	if line != "READY" {
		return fmt.Errorf("peer reply %q: expected READY", line)
	}
	if busy {
		if err = p.mapping(&client, stdin, ready, true); err != nil {
			return err
		}
		_ = command.Wait()
		return nil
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
	if _, err = client.FilesUpdated(context.Background(), &files.Update{}); err == nil {
		return errors.New("disconnect treated as success")
	}
	fmt.Println("PASS EXTERNAL disconnect")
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
