package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

// The NDK clang that Gradle passes for the Android target; Cargo and cc use the same names.
const androidCompiler = "CC_aarch64_linux_android"

func (t *tool) command(dir, name string, arguments ...string) *exec.Cmd {
	command := exec.Command(name, arguments...)
	command.Dir = filepath.Join(t.root, dir)
	command.Stderr = os.Stderr
	return command
}

func run(command *exec.Cmd) error {
	if command.Stdout == nil {
		command.Stdout = os.Stdout
	}
	if err := command.Run(); err != nil {
		return fmt.Errorf("%s: %w", strings.Join(command.Args, " "), err)
	}
	return nil
}

// cargoArtifact builds one Android artifact and returns the executable Cargo reports.
func (t *tool) cargoArtifact(arguments ...string) (string, error) {
	arguments = append([]string{arguments[0], "--locked", "--target", "aarch64-linux-android",
		"--message-format=json-render-diagnostics"}, arguments[1:]...)
	command := t.command("", "cargo", arguments...)
	out, err := command.Output()
	if err != nil {
		return "", fmt.Errorf("cargo %s: %w", strings.Join(arguments, " "), err)
	}
	executable := ""
	scanner := bufio.NewScanner(bytes.NewReader(out))
	scanner.Buffer(nil, 64<<20)
	for scanner.Scan() {
		var message struct {
			Executable *string `json:"executable"`
		}
		if json.Unmarshal(scanner.Bytes(), &message) == nil && message.Executable != nil {
			executable = *message.Executable
		}
	}
	if executable == "" {
		return "", fmt.Errorf("cargo %s produced no executable", strings.Join(arguments, " "))
	}
	return executable, nil
}

// example builds a shim example for the device in release mode.
func (t *tool) example(name string, features ...string) (string, error) {
	arguments := []string{"build", "--manifest-path", "shim/Cargo.toml", "--release", "--example", name}
	if len(features) > 0 {
		arguments = append(arguments, "--features", strings.Join(features, ","))
	}
	return t.cargoArtifact(arguments...)
}

// goAndroid prepares a go command in core for the Android product target.
func (t *tool) goAndroid(arguments ...string) (*exec.Cmd, error) {
	compiler := os.Getenv(androidCompiler)
	if compiler == "" {
		return nil, fmt.Errorf("%s is not set; run through ./gradlew device", androidCompiler)
	}
	command := t.command("core", "go", arguments...)
	command.Env = append(os.Environ(), "GOOS=android", "GOARCH=arm64", "CGO_ENABLED=1",
		"GOFLAGS=-buildvcs=false", "CC="+compiler)
	return command, nil
}

// goBuild builds a device program from core; overlay maps virtual package files to real ones.
// Drivers that never read resources use the assets API backend and skip the embedded payload.
func (t *tool) goBuild(output string, mobileAssets bool, overlay map[string]string, packages ...string) error {
	arguments := []string{"build", "-o", output}
	if mobileAssets {
		arguments = append(arguments, "-tags=rosetta_mobile_assets")
	}
	if overlay != nil {
		file := filepath.Join(t.report, "overlay.json")
		replace := map[string]map[string]string{"Replace": overlay}
		encoded, err := json.Marshal(replace)
		if err != nil {
			return err
		}
		if err := os.WriteFile(file, encoded, 0o644); err != nil {
			return err
		}
		arguments = append(arguments, "-overlay="+file)
	}
	command, err := t.goAndroid(append(arguments, packages...)...)
	if err != nil {
		return err
	}
	return run(command)
}

// probeOverlay places the files of a shim/tools directory into the systrap copy, so a
// diagnostic driver reaches the unexported queue and syscall types without editing them.
func (t *tool) probeOverlay(directory, prefix string) (map[string]string, error) {
	sources, err := filepath.Glob(filepath.Join(t.root, directory, "*.go"))
	if err != nil || len(sources) == 0 {
		return nil, fmt.Errorf("no overlay sources in %s: %v", directory, err)
	}
	overlay := map[string]string{}
	systrap := filepath.Join(t.root, "core/pkg/sentry/platform/systrap")
	for _, source := range sources {
		overlay[filepath.Join(systrap, prefix+filepath.Base(source))] = source
	}
	return overlay, nil
}
