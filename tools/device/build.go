package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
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

func (t *tool) bazelBin() string {
	if bin := os.Getenv("BAZEL"); bin != "" {
		return bin
	}
	if bin, err := exec.LookPath("bazelisk"); err == nil {
		return bin
	}
	if bin := cachedBazelBin(t.root); bin != "" {
		return bin
	}
	return "bazel"
}

func cachedBazelBin(root string) string {
	rawVer, err := os.ReadFile(filepath.Join(root, ".bazelversion"))
	if err != nil {
		return ""
	}
	version := strings.TrimSpace(string(rawVer))
	if version == "" {
		return ""
	}
	arch := runtime.GOARCH
	if arch == "amd64" {
		arch = "x86_64"
	}
	classifier := runtime.GOOS + "-" + arch
	exe := "bazel"
	if runtime.GOOS == "windows" {
		exe = "bazel.exe"
	}
	gradleHome := os.Getenv("GRADLE_USER_HOME")
	if gradleHome == "" {
		home, err := os.UserHomeDir()
		if err != nil || home == "" {
			return ""
		}
		gradleHome = filepath.Join(home, ".gradle")
	}
	candidate := filepath.Join(gradleHome, "bazel-toolchains", version, classifier, exe)
	info, err := os.Stat(candidate)
	if err != nil || info.IsDir() {
		return ""
	}
	return candidate
}

type bepEvent struct {
	ID struct {
		NamedSet *struct {
			ID string `json:"id"`
		} `json:"namedSet"`
		TargetCompleted *struct {
			Label  string `json:"label"`
			Aspect string `json:"aspect"`
		} `json:"targetCompleted"`
	} `json:"id"`
	NamedSetOfFiles *bepNamedSet `json:"namedSetOfFiles"`
	Completed       *struct {
		Success     bool `json:"success"`
		OutputGroup []struct {
			Name     string `json:"name"`
			FileSets []struct {
				ID string `json:"id"`
			} `json:"fileSets"`
		} `json:"outputGroup"`
	} `json:"completed"`
}

type bepNamedSet struct {
	Files    []bepFile `json:"files"`
	FileSets []struct {
		ID string `json:"id"`
	} `json:"fileSets"`
}

type bepFile struct {
	PathPrefix []string `json:"pathPrefix"`
	Name       string   `json:"name"`
	URI        string   `json:"uri"`
}

// bazelBuildOutputs builds one or more Bazel targets in a single invocation and resolves their
// absolute output paths directly from the Build Event Protocol JSON stream.
func (t *tool) bazelBuildOutputs(config string, targets ...string) (map[string][]string, []string, error) {
	bin := t.bazelBin()
	bepFile, err := os.CreateTemp("", "bazel-bep-*.json")
	if err != nil {
		return nil, nil, err
	}
	bepPath := bepFile.Name()
	if err := bepFile.Close(); err != nil {
		_ = os.Remove(bepPath)
		return nil, nil, err
	}
	defer func() { _ = os.Remove(bepPath) }()

	buildArgs := []string{
		"build",
		"--remote_download_toplevel",
		"--build_event_json_file=" + bepPath,
	}
	if config != "" {
		buildArgs = append(buildArgs, "--config="+config)
	}
	buildArgs = append(buildArgs, targets...)

	build := t.command("", bin, buildArgs...)
	build.Stdout = os.Stderr
	if err := run(build); err != nil {
		return nil, nil, err
	}
	byTarget, paths, err := parseBEPOutputs(t.root, bepPath)
	if err != nil {
		return nil, nil, err
	}
	if len(paths) == 0 {
		return nil, nil, fmt.Errorf("bazel build %s produced no output files", strings.Join(targets, " "))
	}
	return byTarget, paths, nil
}

type bepTargetSets struct {
	label  string
	setIDs []string
}

func readBEPStream(bepPath string) (map[string]*bepNamedSet, []bepTargetSets, error) {
	f, err := os.Open(bepPath)
	if err != nil {
		return nil, nil, fmt.Errorf("open bazel build event json: %w", err)
	}
	defer func() { _ = f.Close() }()

	namedSets := make(map[string]*bepNamedSet)
	var completed []bepTargetSets
	dec := json.NewDecoder(f)
	for {
		var ev bepEvent
		if err := dec.Decode(&ev); err != nil {
			if errors.Is(err, io.EOF) {
				break
			}
			return nil, nil, fmt.Errorf("parse bazel build event json: %w", err)
		}
		if ev.ID.NamedSet != nil && ev.NamedSetOfFiles != nil {
			namedSets[ev.ID.NamedSet.ID] = ev.NamedSetOfFiles
		}
		if ev.ID.TargetCompleted != nil &&
			ev.ID.TargetCompleted.Aspect == "" &&
			ev.Completed != nil &&
			ev.Completed.Success {
			label := strings.TrimLeft(ev.ID.TargetCompleted.Label, "@")
			var ids []string
			for _, og := range ev.Completed.OutputGroup {
				if og.Name != "default" {
					continue
				}
				for _, fileSet := range og.FileSets {
					ids = append(ids, fileSet.ID)
				}
			}
			completed = append(completed, bepTargetSets{label: label, setIDs: ids})
		}
	}
	return namedSets, completed, nil
}

func parseBEPOutputs(root, bepPath string) (map[string][]string, []string, error) {
	namedSets, completed, err := readBEPStream(bepPath)
	if err != nil {
		return nil, nil, err
	}

	byTarget := make(map[string][]string, len(completed))
	seenPerTarget := make(map[string]map[string]struct{}, len(completed))
	seenGlobal := make(map[string]struct{})
	var paths []string

	for _, tc := range completed {
		visitedSets := make(map[string]struct{})
		targetSeen := seenPerTarget[tc.label]
		if targetSeen == nil {
			targetSeen = make(map[string]struct{})
			seenPerTarget[tc.label] = targetSeen
		}
		var walk func(id string) error
		walk = func(id string) error {
			if _, ok := visitedSets[id]; ok {
				return nil
			}
			visitedSets[id] = struct{}{}
			ns := namedSets[id]
			if ns == nil {
				return nil
			}
			for _, file := range ns.Files {
				full, err := resolveBEPFile(root, file)
				if err != nil {
					return err
				}
				if full == "" {
					continue
				}
				if _, err := os.Stat(full); err != nil {
					return fmt.Errorf("bazel output missing: %s: %w", full, err)
				}
				if _, dup := targetSeen[full]; !dup {
					targetSeen[full] = struct{}{}
					byTarget[tc.label] = append(byTarget[tc.label], full)
				}
				if _, dup := seenGlobal[full]; !dup {
					seenGlobal[full] = struct{}{}
					paths = append(paths, full)
				}
			}
			for _, child := range ns.FileSets {
				if err := walk(child.ID); err != nil {
					return err
				}
			}
			return nil
		}
		for _, id := range tc.setIDs {
			if err := walk(id); err != nil {
				return nil, nil, err
			}
		}
	}
	return byTarget, paths, nil
}

func resolveBEPFile(root string, file bepFile) (string, error) {
	if strings.HasPrefix(file.URI, "file://") {
		u, err := url.Parse(file.URI)
		if err != nil {
			return "", fmt.Errorf("parse bazel BEP file URI %q: %w", file.URI, err)
		}
		p := u.Path
		if runtime.GOOS == "windows" && len(p) >= 3 && p[0] == '/' && p[2] == ':' {
			p = p[1:]
		}
		return filepath.FromSlash(p), nil
	}
	if file.Name == "" {
		return "", nil
	}
	parts := make([]string, 0, len(file.PathPrefix)+2)
	parts = append(parts, root)
	parts = append(parts, file.PathPrefix...)
	parts = append(parts, filepath.FromSlash(file.Name))
	return filepath.Join(parts...), nil
}

func firstTargetOutput(outputs map[string][]string, target string) (string, error) {
	files := outputs[target]
	if len(files) == 0 {
		return "", fmt.Errorf("bazel build produced no output for %s", target)
	}
	return files[0], nil
}

// bazelBuild builds one or more Bazel targets and returns their absolute output file paths.
func (t *tool) bazelBuild(config string, targets ...string) ([]string, error) {
	_, paths, err := t.bazelBuildOutputs(config, targets...)
	return paths, err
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
