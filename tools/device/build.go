package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/bazelbuild/rules_go/go/runfiles"
)

// Runfile locations injected by Bazel x_defs on //tools/device:device.
var (
	rlocDevtools     string
	rlocBusybox      string
	rlocGuestLibc    string
	rlocLLVMObjcopy  string
	rlocLLVMObjdump  string
	rlocSDKCMake     string
	rlocSDKCTest     string
	rlocNDKClang     string
	rlocNDKClangXX   string
	rlocArm64Sysroot string
	rlocX64Sysroot   string
)

func resolveRunfile(rloc string) (string, error) {
	if rloc == "" {
		return "", fmt.Errorf("runfile location is empty; invoke via `bazel run //tools/device -- ...`")
	}
	return runfiles.Rlocation(rloc)
}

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

func bazelBin() string {
	if bin := os.Getenv("BAZEL"); bin != "" {
		return bin
	}
	if bin, err := exec.LookPath("bazelisk"); err == nil {
		return bin
	}
	return "bazel"
}

// bazelBuild builds one or more Bazel targets and returns their absolute output file paths.
func (t *tool) bazelBuild(config string, targets ...string) ([]string, error) {
	bin := bazelBin()
	buildArgs := []string{"build", "--remote_download_toplevel"}
	cqueryArgs := []string{"cquery", "--output=files"}
	if config != "" {
		buildArgs = append(buildArgs, "--config="+config)
		cqueryArgs = append(cqueryArgs, "--config="+config)
	}
	buildArgs = append(buildArgs, targets...)
	cqueryArgs = append(cqueryArgs, strings.Join(targets, " + "))

	build := t.command("", bin, buildArgs...)
	build.Stdout = os.Stderr
	if err := run(build); err != nil {
		return nil, err
	}
	query := t.command("", bin, cqueryArgs...)
	out, err := query.Output()
	if err != nil {
		return nil, fmt.Errorf("bazel cquery %s: %w", strings.Join(targets, " "), err)
	}
	var paths []string
	for _, line := range strings.Split(string(out), "\n") {
		rel := strings.TrimSpace(line)
		if rel == "" {
			continue
		}
		full := filepath.Join(t.root, rel)
		if _, err := os.Stat(full); err != nil {
			return nil, fmt.Errorf("bazel output missing: %s: %w", full, err)
		}
		paths = append(paths, full)
	}
	if len(paths) == 0 {
		return nil, fmt.Errorf("bazel build %s produced no output files", strings.Join(targets, " "))
	}
	return paths, nil
}

func (t *tool) bazelBuildSingle(config, target string) (string, error) {
	paths, err := t.bazelBuild(config, target)
	if err != nil {
		return "", err
	}
	return paths[0], nil
}

// pushAndroidLibs builds Android shared library targets and pushes them into d.dir.
func (t *tool) pushAndroidLibs(d *device, config string, targets ...string) error {
	paths, err := t.bazelBuild(config, targets...)
	if err != nil {
		return err
	}
	for _, p := range paths {
		if err := d.push(p, filepath.Base(p)); err != nil {
			return err
		}
	}
	return nil
}

// copyFile copies src to dst with mode, replacing any existing file.
func copyFile(src, dst string, mode os.FileMode) error {
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	data, err := os.ReadFile(src)
	if err != nil {
		return err
	}
	_ = os.Remove(dst)
	return os.WriteFile(dst, data, mode)
}
