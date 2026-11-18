package main

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
)

// device is one temporary working directory on the device.
type device struct {
	serial, dir string
}

func (t *tool) open() (*device, error) {
	d := &device{serial: t.serial}
	out, err := d.output("shell", "mktemp", "-d", "/data/local/tmp/rosetta-"+t.name+".XXXXXX")
	if err != nil {
		return nil, err
	}
	d.dir = strings.TrimSpace(out)
	if !strings.HasPrefix(d.dir, "/data/local/tmp/rosetta-") {
		return nil, fmt.Errorf("mktemp on the device returned %q", d.dir)
	}
	// The app copies its inputs from here with run-as; mktemp creates the directory 0700.
	if _, err := d.output("shell", "chmod", "755", d.dir); err != nil {
		return nil, err
	}
	if properties, err := d.output("shell", "getprop"); err == nil {
		_ = os.WriteFile(filepath.Join(t.report, "device-properties.txt"), []byte(properties), 0o644)
	}
	return d, nil
}

func (d *device) close() {
	_ = d.adb("shell", "rm", "-rf", d.dir).Run()
}

func (d *device) adb(arguments ...string) *exec.Cmd {
	if d.serial != "" {
		arguments = append([]string{"-s", d.serial}, arguments...)
	}
	return exec.Command("adb", arguments...)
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

// path names a file inside the device working directory.
func (d *device) path(name string) string { return d.dir + "/" + name }

// push copies a host file into the working directory and makes it executable.
func (d *device) push(local, name string) error {
	if _, err := d.output("push", local, d.path(name)); err != nil {
		return err
	}
	_, err := d.output("shell", "chmod", "755", d.path(name))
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
		out, err := d.output(append(append([]string{"shell"}, prefix...), "id", flag.name)...)
		if err != nil {
			return 0, 0, err
		}
		if *flag.value, err = strconv.Atoi(strings.TrimSpace(out)); err != nil {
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
	defer file.Close()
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
