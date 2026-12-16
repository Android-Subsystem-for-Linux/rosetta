package main

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
)

// device is one temporary working directory on the device.
type device struct {
	serial, dir, adbPath string
}

func (t *tool) open() (*device, error) {
	d := &device{serial: t.serial, adbPath: resolveAdbBin(t.root)}
	dir, err := d.shell("mktemp", "-d", "/data/local/tmp/rosetta-"+t.name+".XXXXXX")
	if err != nil {
		return nil, err
	}
	d.dir = dir
	if !strings.HasPrefix(d.dir, "/data/local/tmp/rosetta-") {
		return nil, fmt.Errorf("mktemp on the device returned %q", d.dir)
	}
	// The app copies its inputs from here with run-as; mktemp creates the directory 0700.
	if _, err := d.shell("chmod", "755", d.dir); err != nil {
		d.close()
		return nil, err
	}
	if properties, err := d.shell("getprop"); err == nil {
		_ = os.WriteFile(filepath.Join(t.report, "device-properties.txt"), []byte(properties+"\n"), 0o644)
	}
	return d, nil
}

func (d *device) close() {
	_, _ = d.shell("rm", "-rf", d.dir)
}

func resolveAdbBin(root string) string {
	exe := "adb"
	if runtime.GOOS == "windows" {
		exe = "adb.exe"
	}
	checkSDK := func(sdk string) string {
		if sdk == "" {
			return ""
		}
		cand := filepath.Join(sdk, "platform-tools", exe)
		if info, err := os.Stat(cand); err == nil && !info.IsDir() {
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
				trimmed := strings.TrimSpace(line)
				if trimmed == "" || strings.HasPrefix(trimmed, "#") || strings.HasPrefix(trimmed, "!") {
					continue
				}
				k, v, ok := strings.Cut(trimmed, "=")
				if ok && strings.TrimSpace(k) == "sdk.dir" {
					sdk := strings.NewReplacer(`\:`, ":", `\\`, `\`).Replace(strings.TrimSpace(v))
					if cand := checkSDK(sdk); cand != "" {
						return cand
					}
				}
			}
		}
	}
	return "adb"
}

func (d *device) adb(arguments ...string) *exec.Cmd {
	if d.serial != "" {
		arguments = append([]string{"-s", d.serial}, arguments...)
	}
	bin := d.adbPath
	if bin == "" {
		bin = resolveAdbBin("")
	}
	return exec.Command(bin, arguments...)
}

func (d *device) output(arguments ...string) (string, error) {
	command := d.adb(arguments...)
	var stderr bytes.Buffer
	command.Stderr = &stderr
	out, err := command.Output()
	if err != nil {
		return "", fmt.Errorf("adb %s: %w\n%s", strings.Join(arguments, " "), err, stderr.Bytes())
	}
	return string(out), nil
}

// shell runs argv through `adb shell` with proper quoting and returns trimmed stdout.
func (d *device) shell(argv ...string) (string, error) {
	out, err := d.output("shell", quote(argv))
	return strings.TrimSpace(out), err
}

// runAs executes argv inside the app's Android sandbox via `adb shell run-as`.
func (d *device) runAs(argv ...string) (string, error) {
	return d.shell(append([]string{"run-as", appPackage}, argv...)...)
}

// apkPath returns the on-device base APK path of an installed package.
func (d *device) apkPath(pkg string) (string, error) {
	out, err := d.shell("pm", "path", pkg)
	paths := strings.Fields(out)
	if err != nil {
		return "", fmt.Errorf("%s must be installed as exactly one APK: %q: %w", pkg, out, err)
	}
	if len(paths) != 1 || !strings.HasPrefix(paths[0], "package:") {
		return "", fmt.Errorf("%s must be installed as exactly one APK: %q", pkg, out)
	}
	return strings.TrimPrefix(paths[0], "package:"), nil
}

// installed returns the SHA-256 digest of pkg's installed base APK on the device.
func (d *device) installed(pkg string) (string, error) {
	path, err := d.apkPath(pkg)
	if err != nil {
		return "", err
	}
	sum, err := d.shell("sha256sum", path)
	if err != nil {
		return "", err
	}
	fields := strings.Fields(sum)
	if len(fields) == 0 {
		return "", fmt.Errorf("sha256sum %s returned empty output", path)
	}
	return fields[0], nil
}

// path names a file inside the device working directory.
func (d *device) path(name string) string { return d.dir + "/" + name }

// push copies a host file into the working directory and makes it executable.
func (d *device) push(local, name string) error {
	if _, err := d.output("push", local, d.path(name)); err != nil {
		return err
	}
	_, err := d.shell("chmod", "755", d.path(name))
	return err
}

// owner returns the user and group that device commands behind prefix run as. Archives
// carry them so that toybox tar, which always restores ownership, never needs a chown
// the unprivileged user is not allowed to make.
func (d *device) owner(prefix ...string) (uid, gid int, err error) {
	for _, flag := range []struct {
		name  string
		value *int
	}{{"-u", &uid}, {"-g", &gid}} {
		argv := append(append([]string(nil), prefix...), "id", flag.name)
		out, err := d.shell(argv...)
		if err != nil {
			return 0, 0, err
		}
		if *flag.value, err = strconv.Atoi(out); err != nil {
			return 0, 0, fmt.Errorf("id %s on the device: %w", flag.name, err)
		}
	}
	return uid, gid, nil
}

func (d *device) pull(name, local string) error {
	_, err := d.output("pull", d.path(name), local)
	return err
}

// run executes argv on the device and returns the exit status of the device command.
func (d *device) run(argv []string, stdout, stderr io.Writer) (int, error) {
	command := d.adb("shell", quote(argv))
	command.Stdout, command.Stderr = stdout, stderr
	err := command.Run()
	var exit *exec.ExitError
	if errors.As(err, &exit) {
		return exit.ExitCode(), nil
	}
	return 0, err
}

// runLogged runs argv and writes its combined output to the report file and the terminal.
func (d *device) runLogged(argv []string, log string) (int, error) {
	file, err := os.Create(log)
	if err != nil {
		return 0, err
	}
	defer func() { _ = file.Close() }()
	output := io.MultiWriter(file, os.Stdout)
	return d.run(argv, output, output)
}

// quote joins argv into one command line for the device shell.
func quote(argv []string) string {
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
