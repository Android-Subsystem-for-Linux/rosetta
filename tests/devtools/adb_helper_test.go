package devtools

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

type adbClient struct {
	serial string
	bin    string
}

func resolveADBBin() string {
	exe := "adb"
	if runtime.GOOS == "windows" {
		exe = "adb.exe"
	}
	for _, env := range []string{"ANDROID_HOME", "ANDROID_SDK_ROOT"} {
		if sdk := strings.TrimSpace(os.Getenv(env)); sdk != "" {
			cand := filepath.Join(sdk, "platform-tools", exe)
			if info, err := os.Stat(cand); err == nil && !info.IsDir() {
				return cand
			}
		}
	}
	return "adb"
}

func (c adbClient) CommandContext(ctx context.Context, args ...string) *exec.Cmd {
	bin := c.bin
	if bin == "" {
		bin = resolveADBBin()
	}
	full := make([]string, 0, len(args)+2)
	if c.serial != "" {
		full = append(full, "-s", c.serial)
	}
	full = append(full, args...)
	return exec.CommandContext(ctx, bin, full...)
}

func (c adbClient) CombinedOutput(ctx context.Context, args ...string) ([]byte, error) {
	out, err := c.CommandContext(ctx, args...).CombinedOutput()
	if err != nil {
		return out, fmt.Errorf("adb %s: %w: %s", strings.Join(args, " "), err, strings.TrimSpace(string(out)))
	}
	return out, nil
}

func apeArgv(binary string, arguments ...string) []string {
	if runtime.GOOS == "windows" {
		return append([]string{binary}, arguments...)
	}
	return append([]string{"/bin/sh", binary}, arguments...)
}

func runscCommand(ctx context.Context, cli, serial string, arguments ...string) *exec.Cmd {
	argv := apeArgv(cli, append([]string{"--device", serial, "runsc"}, arguments...)...)
	cmd := exec.CommandContext(ctx, argv[0], argv[1:]...)
	cmd.Cancel = func() error { return cmd.Process.Signal(os.Interrupt) }
	cmd.WaitDelay = 5 * time.Second
	return cmd
}
