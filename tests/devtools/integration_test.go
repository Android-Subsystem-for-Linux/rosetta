package devtools

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

type adbBridge struct {
	Serial string
}

func (b adbBridge) Run(ctx context.Context, args ...string) ([]byte, error) {
	full := make([]string, 0, len(args)+2)
	if b.Serial != "" {
		full = append(full, "-s", b.Serial)
	}
	full = append(full, args...)
	out, err := exec.CommandContext(ctx, "adb", full...).CombinedOutput()
	if err != nil {
		return out, fmt.Errorf("adb %s: %w: %s", strings.Join(args, " "), err, strings.TrimSpace(string(out)))
	}
	return out, nil
}

func token() (string, error) {
	var raw [16]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(raw[:]), nil
}

// These tests use the installed product APK and an explicitly prepared rootfs.
// Ordinary host checks do not implicitly claim Android coverage.
type androidFixture struct {
	bridge    adbBridge
	devtools  string
	root      string
	directory string
}

const fixtureAnnotation = "com.github.rosetta.test"
const fixtureAnnotationValue = "saved \"annotation\"\n雪"

type cliClient struct {
	command        *exec.Cmd
	stdout, stderr bytes.Buffer
	done           chan struct{}
	err            error
}

func startCLI(t *testing.T, command *exec.Cmd) *cliClient {
	t.Helper()
	client := &cliClient{command: command, done: make(chan struct{})}
	command.Stdout, command.Stderr = &client.stdout, &client.stderr
	// Give the CLI a chance to remove its adb reverse mapping on test cancellation.
	command.Cancel = func() error { return command.Process.Signal(os.Interrupt) }
	command.WaitDelay = 5 * time.Second
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	go func() { client.err = command.Wait(); close(client.done) }()
	t.Cleanup(func() {
		select {
		case <-client.done:
		default:
			_ = command.Cancel()
			<-client.done
		}
	})
	return client
}

func (c *cliClient) finished(t *testing.T) {
	t.Helper()
	select {
	case <-c.done:
	case <-time.After(30 * time.Second):
		t.Fatalf("CLI did not finish: %v", c.command.Args)
	}
}

func newAndroidFixture(t *testing.T) *androidFixture {
	t.Helper()
	serial := os.Getenv("DEVTOOLS_ANDROID_DEVICE")
	if serial == "" {
		t.Skip("set DEVTOOLS_ANDROID_DEVICE, DEVTOOLS_ANDROID_CLI and DEVTOOLS_ANDROID_ROOTFS for installed-APK validation")
	}
	binary, root := os.Getenv("DEVTOOLS_ANDROID_CLI"), os.Getenv("DEVTOOLS_ANDROID_ROOTFS")
	if !filepath.IsAbs(binary) || !strings.HasPrefix(root, "/data/") {
		t.Fatal("explicit absolute CLI/rootfs inputs required")
	}
	fixture := &androidFixture{bridge: adbBridge{Serial: serial}, devtools: binary, root: root, directory: t.TempDir()}
	if value := fixture.adb(t, "shell", "id", "-u"); strings.TrimSpace(value) != "2000" {
		t.Fatalf("ordinary shell UID required: %s", value)
	}
	return fixture
}

func TestAndroidProvider(t *testing.T) {
	fixture := newAndroidFixture(t)
	t.Run("cold_boot_and_exit", func(t *testing.T) {
		fixture.adb(t, "shell", "am", "force-stop", "com.github.rosetta.app")
		stdout, stderr, code := fixture.run(t, []string{"sh", "-c", "printf 'stdout-marker'; printf 'stderr-marker' >&2; exit 37"}, nil)
		if code != 37 || string(stdout) != "stdout-marker" || string(stderr) != "stderr-marker" {
			t.Fatalf("exit=%d stdout=%q stderr=%q", code, stdout, stderr)
		}
	})
	t.Run("binary_stdio_and_warm_bootstrap", func(t *testing.T) {
		for _, size := range []int{0, 17, 1024 * 1024} {
			t.Run(fmt.Sprint(size), func(t *testing.T) {
				payload := make([]byte, size)
				for i := range payload {
					payload[i] = byte(i*73 + 19)
				}
				stdout, stderr, code := fixture.run(t, []string{"cat"}, payload)
				if code != 0 || !bytes.Equal(stdout, payload) || len(stderr) != 0 {
					t.Fatalf("size=%d exit=%d stdout=%d stderr=%q", size, code, len(stdout), stderr)
				}
			})
		}
	})
	t.Run("parallel_clients", func(t *testing.T) {
		results := make(chan error, 2)
		for i := 0; i < 2; i++ {
			command := fixture.command(t, []string{"sh", "-c", "/bin/busybox sleep 1; printf parallel"})
			go func() {
				var output, errors bytes.Buffer
				command.Stdout, command.Stderr = &output, &errors
				err := command.Run()
				if err != nil || output.String() != "parallel" || errors.Len() != 0 {
					results <- fmt.Errorf("parallel run: %v, stdout=%q stderr=%q", err, output.String(), errors.String())
					return
				}
				results <- nil
			}()
		}
		for i := 0; i < 2; i++ {
			if err := <-results; err != nil {
				t.Error(err)
			}
		}
	})
	t.Run("exec_pause_resume_and_linux_signal", func(t *testing.T) {
		fixture.controlSession(t, false)
	})
	t.Run("cancel_blocked_stdin", func(t *testing.T) {
		fixture.controlSession(t, true)
	})
	t.Run("supervisor_process_death", func(t *testing.T) {
		fixture.supervisorDeath(t)
	})
	fixture.waitAbsent(t, "")
	if reverse := fixture.adb(t, "reverse", "--list"); strings.TrimSpace(reverse) != "" {
		t.Fatalf("reverse mapping leaked: %s", reverse)
	}
}

func (f *androidFixture) adb(t *testing.T, args ...string) string {
	t.Helper()
	value, err := f.bridge.Run(t.Context(), args...)
	if err != nil {
		t.Fatal(err)
	}
	return string(value)
}

// runsc builds a devtools command line of the fixture device.
func (f *androidFixture) runsc(ctx context.Context, args ...string) *exec.Cmd {
	full := append([]string{"--device", f.bridge.Serial, "runsc"}, args...)
	if runtime.GOOS == "windows" {
		return exec.CommandContext(ctx, f.devtools, full...)
	}
	return exec.CommandContext(ctx, "/bin/sh", append([]string{f.devtools}, full...)...)
}

func (f *androidFixture) command(t *testing.T, args []string) *exec.Cmd {
	t.Helper()
	return f.commandForProcess(t, specs.Process{
		Args: append([]string{"/bin/busybox"}, args...),
		Env:  []string{"PATH=/bin"}, Cwd: "/",
	})
}

func (f *androidFixture) commandForProcess(t *testing.T, process specs.Process) *exec.Cmd {
	t.Helper()
	id, err := token()
	if err != nil {
		t.Fatal(err)
	}
	directory, err := os.MkdirTemp(f.directory, "bundle-")
	if err != nil {
		t.Fatal(err)
	}
	spec := specs.Spec{
		Version: "1.0.2", Root: &specs.Root{Path: f.root}, Process: &process,
		Annotations: map[string]string{fixtureAnnotation: fixtureAnnotationValue},
		Mounts: []specs.Mount{
			{Destination: "/proc", Type: "proc"},
			{Destination: "/dev", Type: "devtmpfs"},
			{Destination: "/tmp", Type: "tmpfs"},
		},
	}
	data, err := json.Marshal(spec)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(directory, "config.json"), data, 0600); err != nil {
		t.Fatal(err)
	}
	adb, err := exec.LookPath("adb")
	if err != nil {
		t.Fatal(err)
	}
	wrapper := filepath.Join(directory, "bin")
	if err := os.Mkdir(wrapper, 0700); err != nil {
		t.Fatal(err)
	}
	// Trace real adb invocations without introducing a production test hook.
	script := "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$ROSETTA_RUNSC_TRACE\"\nexec '" + strings.ReplaceAll(adb, "'", "'\\''") + "' \"$@\"\n"
	if err := os.WriteFile(filepath.Join(wrapper, "adb"), []byte(script), 0700); err != nil {
		t.Fatal(err)
	}
	command := f.runsc(t.Context(), "run", "--bundle", directory, "runsc-test-"+id)
	command.Env = append(os.Environ(), "PATH="+wrapper+string(os.PathListSeparator)+os.Getenv("PATH"), "ROSETTA_RUNSC_TRACE="+filepath.Join(directory, "adb.log"))
	return command
}

func (f *androidFixture) run(t *testing.T, args []string, input []byte) ([]byte, []byte, int) {
	t.Helper()
	command := f.command(t, args)
	command.Stdin = bytes.NewReader(input)
	var stdout, stderr bytes.Buffer
	command.Stdout, command.Stderr = &stdout, &stderr
	err := command.Run()
	code := 0
	if err != nil {
		exit, ok := err.(*exec.ExitError)
		if !ok {
			t.Fatal(err)
		}
		code = exit.ExitCode()
	}
	trace, err := os.ReadFile(filepath.Join(command.Args[len(command.Args)-2], "adb.log"))
	if err != nil {
		t.Fatal(err)
	}
	calls := string(trace)
	if strings.Contains(t.Name(), "/cold_boot_and_exit") {
		if strings.Count(calls, "shell am start-foreground-service") != 1 {
			t.Fatalf("cold FGS calls: %s", calls)
		}
	} else if strings.Contains(t.Name(), "/binary_stdio_and_warm_bootstrap/") {
		if strings.Count(calls, "shell -T content read") != 1 || strings.Contains(calls, "shell am") {
			t.Fatalf("warm bootstrap repeated: %s", calls)
		}
	}
	if strings.Count(calls, "reverse --remove") != 1 {
		t.Fatalf("mapping not released once: %s", calls)
	}
	return stdout.Bytes(), stderr.Bytes(), code
}

func (f *androidFixture) controlSession(t *testing.T, cancelInput bool) {
	t.Helper()
	command := f.command(t, []string{"sleep", "60"})
	id := command.Args[len(command.Args)-1]
	if cancelInput {
		command.Stdin = bytes.NewReader(bytes.Repeat([]byte("x"), 8*1024*1024))
	}
	var stderr bytes.Buffer
	command.Stderr = &stderr
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() {
		if command.ProcessState == nil {
			_ = command.Process.Kill()
			_ = command.Wait()
		}
	}()
	deadline := time.Now().Add(30 * time.Second)
	for {
		state, err := f.runsc(t.Context(), "state", id).Output()
		var current cliContainerState
		if err == nil && json.Unmarshal(state, &current) == nil && current.Status == specs.StateRunning {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("container did not start: %s", stderr.String())
		}
		time.Sleep(100 * time.Millisecond)
	}
	if cancelInput {
		if err := command.Process.Signal(os.Interrupt); err != nil {
			t.Fatal(err)
		}
	} else {
		execCommand := f.runsc(t.Context(), "exec", id, "/bin/busybox", "sh", "-c", "printf 'two words'; exit 23")
		value, err := execCommand.Output()
		exit, ok := err.(*exec.ExitError)
		if !ok || exit.ExitCode() != 23 || string(value) != "two words" {
			t.Fatalf("exec: %q, %v", value, err)
		}
		for _, operation := range []string{"pause", "resume"} {
			if value, err := f.runsc(t.Context(), operation, id).CombinedOutput(); err != nil {
				t.Fatalf("%s: %v, %s", operation, err, value)
			}
		}
		if value, err := f.runsc(t.Context(), "kill", "--all", id, "KILL").CombinedOutput(); err != nil {
			t.Fatalf("kill: %v, %s", err, value)
		}
	}
	done := make(chan error, 1)
	go func() { done <- command.Wait() }()
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("terminated CLI unexpectedly returned success")
		}
	case <-time.After(15 * time.Second):
		t.Fatalf("CLI failed to terminate: %s", stderr.String())
	}
	f.waitAbsent(t, id)
}

func (f *androidFixture) waitAbsent(t *testing.T, id string) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	for {
		output, err := f.runsc(ctx, "list", "--quiet").CombinedOutput()
		if err != nil {
			t.Fatalf("list failed: %v %s", err, output)
		}
		if (id == "" && len(output) == 0) || (id != "" && !slices.Contains(strings.Split(string(output), "\n"), id)) {
			return
		}
		if ctx.Err() != nil {
			t.Fatalf("container leaked: %s", output)
		}
		time.Sleep(100 * time.Millisecond)
	}
}

func (f *androidFixture) supervisorDeath(t *testing.T) {
	t.Helper()
	command := f.command(t, []string{"sleep", "60"})
	id := command.Args[len(command.Args)-1]
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() {
		if command.ProcessState == nil {
			_ = command.Process.Kill()
			_ = command.Wait()
		}
	}()
	deadline := time.Now().Add(30 * time.Second)
	for {
		state, err := f.runsc(t.Context(), "state", id).Output()
		var current cliContainerState
		if err == nil && json.Unmarshal(state, &current) == nil && current.Status == specs.StateRunning {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("container not running before death: %s", state)
		}
		time.Sleep(100 * time.Millisecond)
	}
	wait := f.startWait(t, id, true)
	pid := strings.TrimSpace(f.adb(t, "shell", "pidof", "com.github.rosetta.app:supervisor"))
	if strings.ContainsAny(pid, " \n\r") || pid == "" {
		t.Fatalf("ambiguous Supervisor PID %q", pid)
	}
	f.adb(t, "shell", "am", "crash", pid)
	done := make(chan error, 1)
	go func() { done <- command.Wait() }()
	select {
	case err := <-done:
		if err == nil {
			t.Fatal("process death appeared as successful CLI completion")
		}
	case <-time.After(15 * time.Second):
		t.Fatal("CLI did not observe Supervisor process death")
	}
	wait.finished(t)
	if wait.err == nil || wait.stdout.Len() != 0 || wait.stderr.Len() == 0 {
		t.Fatalf("wait did not report Supervisor death: %v stdout=%q stderr=%q", wait.err, &wait.stdout, &wait.stderr)
	}
	// The original run owner died; explicit management cleanup uses the recovered public API.
	if output, err := f.runsc(t.Context(), "delete", id).CombinedOutput(); err != nil {
		t.Fatalf("recovered delete: %v %s", err, output)
	}
	f.waitAbsent(t, id)
}
