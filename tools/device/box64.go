package main

import (
	"archive/tar"
	"encoding/json"
	"encoding/xml"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
)

const (
	appPackage = "com.github.rosetta.app"
	// box64State names the run state for the CTest launcher, which is this tool invoked as box64.
	box64State = "ROSETTA_BOX64_STATE"
)

// box64Run is shared between the suite and the CTest launcher of each test.
type box64Run struct {
	Serial string            `json:"serial"`
	Root   string            `json:"root"`   // app-private guest rootfs on the device
	Runsc  string            `json:"runsc"`  // host CLI
	ID     string            `json:"id"`     // container prefix of this run
	Logs   string            `json:"logs"`   // host report directory
	Tests  map[string]string `json:"tests"`  // host test program to CTest name
	Source string            `json:"source"` // third_party/box64
}

// runBox64 evaluates the original Box64 CTest declarations with CMake and, unless -list is
// given, runs them through the installed APK with the host runsc CLI.
func runBox64(t *tool, arguments []string) error {
	set := t.flags("[-list]")
	list := set.Bool("list", false, "only write manifest.json; no device")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	source := filepath.Join(t.root, "third_party/box64")
	ctest, tests, err := t.box64Manifest(source)
	if err != nil {
		return err
	}
	if *list {
		for _, test := range tests {
			fmt.Println(test.Name)
		}
		fmt.Printf("%d upstream tests; manifest: %s\n", len(tests), filepath.Join(t.report, "manifest.json"))
		return nil
	}
	state, err := t.stageBox64(source, tests)
	if err != nil {
		return err
	}
	encoded, err := json.Marshal(state)
	if err != nil {
		return err
	}
	statePath := filepath.Join(t.report, "state.json")
	if err := os.WriteFile(statePath, encoded, 0o644); err != nil {
		return err
	}
	junit := filepath.Join(t.report, "junit.xml")
	suite := exec.Command("ctest", "--test-dir", ctest, "--output-on-failure", "--output-junit", junit, "-j", "1")
	suite.Env = append(box64Environment(), box64State+"="+statePath)
	suite.Stdout, suite.Stderr = os.Stdout, os.Stderr
	ctestErr := suite.Run()
	return t.summarizeBox64(state, tests, junit, ctestErr)
}

// box64Manifest writes a CMake project containing only Box64's own test section, so the
// declarations, conditions and environments are evaluated without building another Box64.
func (t *tool) box64Manifest(source string) (string, []box64Test, error) {
	cmake, err := os.ReadFile(filepath.Join(source, "CMakeLists.txt"))
	if err != nil {
		return "", nil, err
	}
	const marker = "\nINCLUDE(CPack)\n"
	if strings.Count(string(cmake), marker) != 1 {
		return "", nil, fmt.Errorf("the Box64 CTest section moved; review the integration")
	}
	harness := filepath.Join(t.report, "harness")
	if err := os.MkdirAll(harness, 0o755); err != nil {
		return "", nil, err
	}
	if err := os.WriteFile(filepath.Join(harness, "upstream.cmake"), []byte(strings.SplitN(string(cmake), marker, 2)[1]), 0o644); err != nil {
		return "", nil, err
	}
	project := fmt.Sprintf("cmake_minimum_required(VERSION 3.22)\nproject(Box64Tests NONE)\nenable_testing()\n"+
		"set(CMAKE_SOURCE_DIR %q)\nset(BOX64 box64)\nset(ANDROID OFF)\nset(BOX32 OFF)\ninclude(upstream.cmake)\n", source)
	if err := os.WriteFile(filepath.Join(harness, "CMakeLists.txt"), []byte(project), 0o644); err != nil {
		return "", nil, err
	}
	ctest := filepath.Join(t.report, "ctest")
	// CTest runs the "box64" program of its build directory: this tool, acting as the launcher.
	self, err := os.Executable()
	if err != nil {
		return "", nil, err
	}
	if err := os.MkdirAll(ctest, 0o755); err != nil {
		return "", nil, err
	}
	if err := os.Symlink(self, filepath.Join(ctest, "box64")); err != nil {
		return "", nil, err
	}
	configure := exec.Command("cmake", "-S", harness, "-B", ctest)
	configure.Env, configure.Stderr = box64Environment(), os.Stderr
	if out, err := configure.Output(); err != nil {
		return "", nil, fmt.Errorf("cmake: %w\n%s", err, out)
	}
	show := exec.Command("ctest", "--test-dir", ctest, "--show-only=json-v1")
	show.Env, show.Stderr = box64Environment(), os.Stderr
	manifest, err := show.Output()
	if err != nil {
		return "", nil, fmt.Errorf("ctest --show-only: %w", err)
	}
	path := filepath.Join(t.report, "manifest.json")
	if err := os.WriteFile(path, manifest, 0o644); err != nil {
		return "", nil, err
	}
	tests, err := readManifest(path)
	if err == nil && len(tests) == 0 {
		err = fmt.Errorf("Box64 declares no tests")
	}
	return ctest, tests, err
}

// box64Environment drops the caller's BOX64_* settings so only the declared ones apply.
func box64Environment() []string {
	var result []string
	for _, item := range os.Environ() {
		if !strings.HasPrefix(item, "BOX64_") && !strings.HasPrefix(item, "INTERPRETER=") {
			result = append(result, item)
		}
	}
	return result
}

// stageBox64 unpacks the test programs, references-free, into a private rootfs of the app.
func (t *tool) stageBox64(source string, tests []box64Test) (*box64Run, error) {
	d := &device{serial: t.serial}
	home, err := d.output("shell", "run-as", appPackage, "pwd")
	if err != nil {
		return nil, fmt.Errorf("the product APK must be installed: %w", err)
	}
	id := fmt.Sprintf("box64-%d", time.Now().Unix())
	private := "files/" + id
	state := &box64Run{Serial: t.serial, Root: strings.TrimSpace(home) + "/" + private,
		Runsc: filepath.Join(t.root, "core/build/bin/runsc"), ID: id, Logs: filepath.Join(t.report, "logs"),
		Tests: map[string]string{}, Source: source}
	files, err := filepath.Glob(filepath.Join(source, "x64lib/*"))
	if err != nil {
		return nil, err
	}
	for _, test := range tests {
		program := test.definitions()["TEST_ARGS"]
		state.Tests[program] = test.Name
		files = append(files, program)
	}
	uid, gid, err := d.owner("run-as", appPackage)
	if err != nil {
		return nil, err
	}
	archive := filepath.Join(t.report, "inputs.tar")
	if err := tarFiles(archive, source, "box64", files, uid, gid); err != nil {
		return nil, err
	}
	defer os.Remove(archive)
	remote := "/data/local/tmp/" + id + ".tar"
	if _, err := d.output("push", archive, remote); err != nil {
		return nil, err
	}
	defer d.output("shell", "rm", "-f", remote)
	directories := []string{"build", "proc", "sys", "dev", "tmp", "var/cache", "home"}
	for i := range directories {
		directories[i] = private + "/" + directories[i]
	}
	for _, step := range [][]string{
		append([]string{"run-as", appPackage, "mkdir", "-p"}, directories...),
		{"run-as", appPackage, "tar", "xf", remote, "-C", private},
		// Match the device setup of the benchmarks: some ROMs stall background starts until the
		// activity has been opened once.
		{"am", "start", "-W", "-n", appPackage + "/" + appPackage + ".MainActivity"},
	} {
		if _, err := d.output("shell", quote(step)); err != nil {
			return nil, err
		}
	}
	return state, nil
}

// tarFiles archives regular files under prefix with paths relative to root.
func tarFiles(archive, root, prefix string, files []string, uid, gid int) error {
	file, err := os.Create(archive)
	if err != nil {
		return err
	}
	defer file.Close()
	writer := tar.NewWriter(file)
	for _, path := range files {
		info, err := os.Stat(path)
		if err != nil {
			return err
		}
		if !info.Mode().IsRegular() {
			continue
		}
		relative, err := filepath.Rel(root, path)
		if err != nil {
			return err
		}
		header, err := tar.FileInfoHeader(info, "")
		if err != nil {
			return err
		}
		header.Name = prefix + "/" + filepath.ToSlash(relative)
		header.Uid, header.Gid, header.Uname, header.Gname = uid, gid, "", ""
		if err := writer.WriteHeader(header); err != nil {
			return err
		}
		source, err := os.Open(path)
		if err != nil {
			return err
		}
		_, err = io.Copy(writer, source)
		source.Close()
		if err != nil {
			return err
		}
	}
	return writer.Close()
}

// box64Guest is the CTest launcher: one container per test through runsc, with the
// declared BOX64_* environment rewritten from host paths to /box64.
func box64Guest(arguments []string) error {
	encoded, err := os.ReadFile(os.Getenv(box64State))
	if err != nil {
		return err
	}
	var state box64Run
	if err := json.Unmarshal(encoded, &state); err != nil {
		return err
	}
	name := state.Tests[arguments[0]]
	if name == "" {
		return fmt.Errorf("%s is not a manifest test", arguments[0])
	}
	logs := filepath.Join(state.Logs, name)
	if err := os.MkdirAll(logs, 0o755); err != nil {
		return err
	}
	relative, err := filepath.Rel(state.Source, arguments[0])
	if err != nil {
		return err
	}
	environment := []string{"PATH=/bin", "HOME=/home"}
	for _, item := range os.Environ() {
		if strings.HasPrefix(item, "BOX64_") {
			environment = append(environment, strings.ReplaceAll(item, state.Source, "/box64"))
		}
	}
	spec := map[string]any{
		"ociVersion": "1.0.2", "hostname": "rosetta", "root": map[string]string{"path": state.Root},
		"process": map[string]any{"args": append([]string{"/box64/" + filepath.ToSlash(relative)}, arguments[1:]...),
			"env": environment, "cwd": "/build"},
		"mounts": []map[string]string{{"destination": "/proc", "type": "proc"}, {"destination": "/sys", "type": "sysfs"},
			{"destination": "/dev", "type": "devtmpfs"}, {"destination": "/tmp", "type": "tmpfs"}},
	}
	bundle, err := json.MarshalIndent(spec, "", "  ")
	if err != nil {
		return err
	}
	if err := os.WriteFile(filepath.Join(logs, "config.json"), bundle, 0o644); err != nil {
		return err
	}
	id := state.ID + "-" + strings.ToLower(strings.ReplaceAll(name, "_", "-"))
	runsc := func(arguments ...string) *exec.Cmd {
		if state.Serial != "" {
			arguments = append([]string{"--device", state.Serial}, arguments...)
		}
		command := exec.Command(state.Runsc, arguments...)
		command.Env = box64Environment()
		return command
	}
	run := runsc("run", "--bundle", logs, id)
	run.Stdout, run.Stderr = os.Stdout, os.Stderr
	if err := run.Start(); err != nil {
		return err
	}
	done := make(chan error, 1)
	go func() { done <- run.Wait() }()
	select {
	case err = <-done:
	case <-time.After(10 * time.Minute):
		_ = run.Process.Kill()
		<-done
		err = exitCode(124)
	}
	if err != nil {
		// runsc run deletes its container on return; only failed runs need cleanup.
		_ = runsc("kill", "--all", id, "9").Run()
		_ = runsc("delete", id).Run()
		if exit, ok := err.(*exec.ExitError); ok {
			return exitCode(exit.ExitCode())
		}
	}
	return err
}

type junitCase struct {
	Name    string    `xml:"name,attr"`
	Failure *struct{} `xml:"failure"`
	Skipped *struct{} `xml:"skipped"`
}

// summarizeBox64 passes a test only when CTest passed it and its container is gone.
func (t *tool) summarizeBox64(state *box64Run, tests []box64Test, junit string, ctestErr error) error {
	data, err := os.ReadFile(junit)
	if err != nil {
		return err
	}
	var suite struct {
		Cases []junitCase `xml:"testcase"`
	}
	if err := xml.Unmarshal(data, &suite); err != nil {
		return err
	}
	passed := map[string]bool{}
	for _, c := range suite.Cases {
		passed[c.Name] = c.Failure == nil && c.Skipped == nil
	}
	list := exec.Command(state.Runsc, "list")
	if state.Serial != "" {
		list.Args = append(list.Args[:1], "--device", state.Serial, "list")
	}
	containers, err := list.Output()
	if err != nil {
		return fmt.Errorf("runsc list: %w", err)
	}
	type result struct {
		Name   string `json:"name"`
		Passed bool   `json:"passed"`
	}
	var results []result
	total := 0
	for _, test := range tests {
		id := state.ID + "-" + strings.ToLower(strings.ReplaceAll(test.Name, "_", "-"))
		ok := passed[test.Name] && !strings.Contains(string(containers), id)
		if ok {
			total++
		}
		results = append(results, result{test.Name, ok})
	}
	summary, err := json.MarshalIndent(map[string]any{"passed": total, "total": len(tests), "tests": results}, "", "  ")
	if err != nil {
		return err
	}
	if err := os.WriteFile(filepath.Join(t.report, "summary.json"), append(summary, '\n'), 0o644); err != nil {
		return err
	}
	fmt.Printf("Box64: %d/%d passed; results: %s\n", total, len(tests), t.report)
	if ctestErr != nil || total != len(tests) {
		return exitCode(1)
	}
	return nil
}
