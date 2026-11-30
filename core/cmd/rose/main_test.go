package main

import (
	"bytes"
	"io"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"
)

// capture runs one command line with the process streams redirected.
func capture(t *testing.T, args ...string) (int, string, string) {
	t.Helper()
	outRead, outWrite, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	errRead, errWrite, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	originalOut, originalErr := os.Stdout, os.Stderr
	os.Stdout, os.Stderr = outWrite, errWrite
	var stdout, stderr bytes.Buffer
	var wait sync.WaitGroup
	wait.Add(2)
	go func() { defer wait.Done(); _, _ = io.Copy(&stdout, outRead) }()
	go func() { defer wait.Done(); _, _ = io.Copy(&stderr, errRead) }()
	code := run(args)
	os.Stdout, os.Stderr = originalOut, originalErr
	if err := outWrite.Close(); err != nil {
		t.Fatal(err)
	}
	if err := errWrite.Close(); err != nil {
		t.Fatal(err)
	}
	wait.Wait()
	return code, stdout.String(), stderr.String()
}

func TestRootCommandLines(t *testing.T) {
	t.Setenv("ANDROID_SERIAL", "environment-device")
	for _, test := range []struct {
		name   string
		args   []string
		code   int
		stdout string
		stderr string
	}{
		{name: "help", args: []string{"--help"}, code: 0, stdout: "rose [--device <序列号>] <命令> [选项] [参数]"},
		{name: "help_lists_commands", args: []string{"--help"}, code: 0, stdout: "docker  把设备的 Docker Engine 转发到本机"},
		{name: "version", args: []string{"runsc", "--version"}, code: 0, stdout: "runsc version rosetta "},
		{name: "docker_help", args: []string{"docker", "--help"}, code: 0, stderr: "rose docker"},
		{name: "docker_device_misplaced", args: []string{"docker", "--device", "phone"}, code: 2, stderr: "flag provided but not defined"},
		{name: "runsc_device_misplaced", args: []string{"runsc", "--device", "phone", "list"}, code: 2, stderr: "flag provided but not defined"},
		{name: "network_misplaced", args: []string{"--network", "none", "runsc", "list"}, code: 2, stderr: "flag provided but not defined"},
		{name: "empty_device", args: []string{"--device=", "runsc", "list"}, code: 2, stderr: "设备序列号不能为空"},
		{name: "missing_command", code: 2, stderr: "缺命令"},
		{name: "unknown_command", args: []string{"bogus"}, code: 2, stderr: `未知命令 "bogus"`},
	} {
		t.Run(test.name, func(t *testing.T) {
			code, stdout, stderr := capture(t, test.args...)
			if code != test.code {
				t.Fatalf("exit=%d stdout=%q stderr=%q", code, stdout, stderr)
			}
			if test.stdout != "" && !strings.Contains(stdout, test.stdout) {
				t.Fatalf("stdout=%q lacks %q", stdout, test.stdout)
			}
			if test.stderr != "" && !strings.Contains(stderr, test.stderr) {
				t.Fatalf("stderr=%q lacks %q", stderr, test.stderr)
			}
			if test.code == 0 && stderr != "" && test.name != "docker_help" {
				t.Fatalf("unexpected stderr %q", stderr)
			}
		})
	}
}

func TestParseKeepsGuestArguments(t *testing.T) {
	guest := []string{"exec", "demo", "--", "app", "--device", "guest", "--help", ""}
	command := rootCommand{device: "environment-device"}
	if err := command.parse(append([]string{"--device", "phone", "runsc"}, guest...)); err != nil {
		t.Fatal(err)
	}
	if command.device != "phone" || !slices.Equal(command.args, guest) {
		t.Fatalf("device=%q args=%q", command.device, command.args)
	}
}

func TestParseKeepsEnvironmentDevice(t *testing.T) {
	command := rootCommand{device: "environment-device"}
	if err := command.parse([]string{"runsc", "list"}); err != nil {
		t.Fatal(err)
	}
	if command.device != "environment-device" || !slices.Equal(command.args, []string{"list"}) {
		t.Fatalf("device=%q args=%q", command.device, command.args)
	}
}
