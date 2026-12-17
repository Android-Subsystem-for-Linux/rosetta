// Package adb provides shared host ADB and Fat APE runsc command helpers
// for device orchestration tools and host integration tests.
package adb

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"time"
)

// Client executes adb commands against one Android device serial.
type Client struct {
	Serial string
	Bin    string
}

// ResolveBin locates adb under ANDROID_HOME, ANDROID_SDK_ROOT, or <root>/local.properties,
// falling back to "adb" on PATH.
func ResolveBin(root string) string {
	exe := "adb"
	if runtime.GOOS == "windows" {
		exe = "adb.exe"
	}
	checkSDK := func(sdk string) string {
		if sdk == "" {
			return ""
		}
		if cand := filepath.Join(sdk, "platform-tools", exe); fileExists(cand) {
			return cand
		}
		return ""
	}
	for _, env := range []string{"ANDROID_HOME", "ANDROID_SDK_ROOT"} {
		if cand := checkSDK(strings.TrimSpace(os.Getenv(env))); cand != "" {
			return cand
		}
	}
	if root != "" {
		if raw, err := os.ReadFile(filepath.Join(root, "local.properties")); err == nil {
			for _, line := range strings.Split(string(raw), "\n") {
				s := strings.TrimSpace(line)
				if s == "" || s[0] == '#' || s[0] == '!' {
					continue
				}
				if k, v, ok := strings.Cut(s, "="); ok && strings.TrimSpace(k) == "sdk.dir" {
					if cand := checkSDK(strings.NewReplacer(`\:`, ":", `\\`, `\`).Replace(strings.TrimSpace(v))); cand != "" {
						return cand
					}
				}
			}
		}
	}
	return "adb"
}

func fileExists(p string) bool {
	info, err := os.Stat(p)
	return err == nil && !info.IsDir()
}

func (c Client) Command(args ...string) *exec.Cmd {
	return c.CommandContext(context.Background(), args...)
}

func (c Client) CommandContext(ctx context.Context, args ...string) *exec.Cmd {
	bin := c.Bin
	if bin == "" {
		bin = ResolveBin("")
	}
	if c.Serial != "" {
		args = append(append(make([]string, 0, len(args)+2), "-s", c.Serial), args...)
	}
	return exec.CommandContext(ctx, bin, args...)
}

func (c Client) CombinedOutput(ctx context.Context, args ...string) ([]byte, error) {
	out, err := c.CommandContext(ctx, args...).CombinedOutput()
	if err != nil {
		return out, fmt.Errorf("adb %s: %w: %s", strings.Join(args, " "), err, strings.TrimSpace(string(out)))
	}
	return out, nil
}

func (c Client) Output(args ...string) (string, error) {
	cmd := c.Command(args...)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		return "", fmt.Errorf("adb %s: %w\n%s", strings.Join(args, " "), err, stderr.Bytes())
	}
	return string(out), nil
}

func (c Client) Shell(argv ...string) (string, error) {
	out, err := c.Output("shell", Quote(argv))
	return strings.TrimSpace(out), err
}

func (c Client) RunAs(pkg string, argv ...string) (string, error) {
	return c.Shell(append([]string{"run-as", pkg}, argv...)...)
}

func (c Client) GetProp(key string) string {
	out, _ := c.Shell("getprop", key)
	return out
}

func (c Client) APKPath(pkg string) (string, error) {
	out, err := c.Shell("pm", "path", pkg)
	paths := strings.Fields(out)
	if err != nil {
		return "", fmt.Errorf("%s must be installed as exactly one APK: %q: %w", pkg, out, err)
	}
	if len(paths) != 1 || !strings.HasPrefix(paths[0], "package:") {
		return "", fmt.Errorf("%s must be installed as exactly one APK: %q", pkg, out)
	}
	return strings.TrimPrefix(paths[0], "package:"), nil
}

func (c Client) InstalledSHA256(pkg string) (string, error) {
	p, err := c.APKPath(pkg)
	if err != nil {
		return "", err
	}
	sum, err := c.Shell("sha256sum", p)
	if err != nil {
		return "", err
	}
	if fields := strings.Fields(sum); len(fields) > 0 {
		return fields[0], nil
	}
	return "", fmt.Errorf("sha256sum %s returned empty output", p)
}

func (c Client) InstallAPK(apk string, allowTest bool) error {
	args := []string{"install", "-r"}
	if allowTest {
		args = append(args, "-t")
	}
	_, err := c.Output(append(args, apk)...)
	return err
}

func (c Client) StartActivity(pkg, activity string) error {
	_, err := c.Shell("am", "start", "-W", "-n", pkg+"/"+activity)
	return err
}

func (c Client) EnsureScreenAwake() {
	if out, err := c.Shell("dumpsys", "power"); err == nil && !strings.Contains(out, "mWakefulness=Awake") {
		_, _ = c.Shell("input", "keyevent", "KEYCODE_WAKEUP")
		_, _ = c.Shell("wm", "dismiss-keyguard")
		time.Sleep(400 * time.Millisecond)
	}
}

func (c Client) CheckScreenAwake() error {
	if out, _ := c.Shell("dumpsys", "power"); !strings.Contains(out, "mWakefulness=Awake") {
		return fmt.Errorf("the device is asleep; big cores are throttled while the screen is off")
	}
	return nil
}

func (c Client) Owner(prefix ...string) (uid, gid int, err error) {
	for _, f := range []struct {
		name  string
		value *int
	}{{"-u", &uid}, {"-g", &gid}} {
		out, err := c.Shell(append(append([]string(nil), prefix...), "id", f.name)...)
		if err != nil {
			return 0, 0, err
		}
		if *f.value, err = strconv.Atoi(out); err != nil {
			return 0, 0, fmt.Errorf("id %s on the device: %w", f.name, err)
		}
	}
	return uid, gid, nil
}

func (c Client) Run(argv []string, stdout, stderr io.Writer) (int, error) {
	cmd := c.Command("shell", Quote(argv))
	cmd.Stdout, cmd.Stderr = stdout, stderr
	err := cmd.Run()
	var exit *exec.ExitError
	if errors.As(err, &exit) {
		return exit.ExitCode(), nil
	}
	return 0, err
}

func (c Client) RunLogged(argv []string, logPath string) (int, error) {
	file, err := os.Create(logPath)
	if err != nil {
		return 0, err
	}
	defer func() { _ = file.Close() }()
	output := io.MultiWriter(file, os.Stdout)
	return c.Run(argv, output, output)
}

// Quote joins argv into one POSIX shell command line for `adb shell`.
func Quote(argv []string) string {
	words := make([]string, len(argv))
	for i, word := range argv {
		if word != "" && strings.Trim(word, "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-./=:,+@%") == "" {
			words[i] = word
		} else {
			words[i] = "'" + strings.ReplaceAll(word, "'", `'\''`) + "'"
		}
	}
	return strings.Join(words, " ")
}

// APEArgv builds a cross-platform command line for a Fat APE executable without binfmt_misc.
func APEArgv(binary string, arguments ...string) []string {
	if runtime.GOOS == "windows" {
		return append([]string{binary}, arguments...)
	}
	return append([]string{"/bin/sh", binary}, arguments...)
}

// RunscArgv builds the command line for one `devtools --device <serial> runsc ...` invocation.
func RunscArgv(cli, serial string, arguments ...string) []string {
	return APEArgv(cli, append([]string{"--device", serial, "runsc"}, arguments...)...)
}

// RunscCommand returns a context-bound exec.Cmd for `devtools runsc` that sends SIGINT
// on cancellation so the CLI can clean up its adb reverse tunnel.
func RunscCommand(ctx context.Context, cli, serial string, arguments ...string) *exec.Cmd {
	argv := RunscArgv(cli, serial, arguments...)
	cmd := exec.CommandContext(ctx, argv[0], argv[1:]...)
	cmd.Cancel = func() error { return cmd.Process.Signal(os.Interrupt) }
	cmd.WaitDelay = 5 * time.Second
	return cmd
}
