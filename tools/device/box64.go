package main

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/device/adb"
)

const appPackage = "com.github.asl.rosetta"

var box64BaseEnv = []string{"BOX64_LOG=0", "BOX64_NOBANNER=1", "BOX64_DYNACACHE=0"}

// box64Test is one entry of @box64_src//:official_tests_manifest.
type box64Test struct {
	Name      string   `json:"name"`
	Program   string   `json:"program"`
	Args      []string `json:"args"`
	Reference string   `json:"reference"`
	Env       []string `json:"env"`
}

type box64Result struct {
	Name           string   `json:"name"`
	Passed         bool     `json:"passed"`
	Exit           int      `json:"exit"`
	ReferenceMatch bool     `json:"reference_match"`
	TimedOut       bool     `json:"timed_out,omitempty"`
	Seconds        float64  `json:"seconds"`
	Env            []string `json:"env,omitempty"`
}

func readBox64Manifest(path string) ([]box64Test, error) {
	var manifest struct {
		Tests []box64Test `json:"tests"`
	}
	if err := readJSON(path, &manifest); err != nil {
		return nil, fmt.Errorf("%s: %w", path, err)
	}
	if len(manifest.Tests) == 0 {
		return nil, fmt.Errorf("%s: Box64 manifest declares no tests", path)
	}
	return manifest.Tests, nil
}

// indexBox64Data maps relative paths ("tests/test01", "tests/ref01.txt", "x64lib/...")
// to absolute Bazel output paths from @box64_src//:official_tests_data.
func indexBox64Data(paths []string) map[string]string {
	index := make(map[string]string, len(paths))
	for _, p := range paths {
		slash := filepath.ToSlash(p)
		for _, dir := range []string{"/tests/", "/x64lib/"} {
			if pos := strings.LastIndex(slash, dir); pos >= 0 {
				index[slash[pos+1:]] = p
				break
			}
		}
	}
	return index
}

// collectBox64Files gathers all x64lib/* files and each test's program binary from dataFiles.
func collectBox64Files(tests []box64Test, dataFiles map[string]string) (map[string]string, error) {
	staged := map[string]string{}
	for rel, abs := range dataFiles {
		if strings.HasPrefix(rel, "x64lib/") {
			staged[rel] = abs
		}
	}
	for _, test := range tests {
		abs, ok := dataFiles[test.Program]
		if !ok {
			return nil, fmt.Errorf("%s: missing program %s in @box64_src//:official_tests_data", test.Name, test.Program)
		}
		staged[test.Program] = abs
	}
	return staged, nil
}

func (t *tool) loadBox64Suite() (string, []box64Test, map[string]string, error) {
	const (
		manifestTarget = "@box64_src//:official_tests_manifest"
		dataTarget     = "@box64_src//:official_tests_data"
	)
	outputs, _, err := t.bazelBuildOutputs("", manifestTarget, dataTarget)
	if err != nil {
		return "", nil, nil, err
	}
	manifestPath, err := firstTargetOutput(outputs, manifestTarget)
	if err != nil {
		return "", nil, nil, err
	}
	tests, err := readBox64Manifest(manifestPath)
	if err != nil {
		return "", nil, nil, err
	}
	dataPaths, err := targetOutputs(outputs, dataTarget)
	if err != nil {
		return "", nil, nil, err
	}
	return manifestPath, tests, indexBox64Data(dataPaths), nil
}

// runBox64 loads the Bazel-evaluated official Box64 64-bit Linux manifest and, unless -list is
// given, runs every test through the installed APK with the host runsc CLI following upstream
// runTest.cmake semantics (BOX64_LOG=0, BOX64_NOBANNER=1, BOX64_DYNACACHE=0, exit 0, exact stdout).
func runBox64(t *tool, arguments []string) error {
	set := t.flags("[-list]")
	list := set.Bool("list", false, "only write manifest.json; no device")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	manifestSrc, tests, dataFiles, err := t.loadBox64Suite()
	if err != nil {
		return err
	}
	manifestDst := filepath.Join(t.report, "manifest.json")
	if err := copyFile(manifestSrc, manifestDst, 0o644); err != nil {
		return err
	}
	if *list {
		for _, test := range tests {
			fmt.Println(test.Name)
		}
		fmt.Printf("%d upstream tests; manifest: %s\n", len(tests), manifestDst)
		return nil
	}
	if t.serial == "" {
		return fmt.Errorf("-serial is required: runsc connects to that device")
	}
	root, id, err := t.stageBox64(tests, dataFiles)
	if err != nil {
		return err
	}
	return t.executeBox64Runsc(root, id, tests, dataFiles)
}

// box64Environment drops the caller's BOX64_* and INTERPRETER settings so only declared ones apply.
func box64Environment() []string {
	var result []string
	for _, item := range os.Environ() {
		if !strings.HasPrefix(item, "BOX64_") && !strings.HasPrefix(item, "INTERPRETER=") {
			result = append(result, item)
		}
	}
	return result
}

// stageBox64 unpacks the test programs and x64lib (without reference texts) into an app-private rootfs.
func (t *tool) stageBox64(tests []box64Test, dataFiles map[string]string) (string, string, error) {
	d := t.newDevice()
	home, err := d.runAs("pwd")
	if err != nil {
		return "", "", fmt.Errorf("the product APK must be installed: %w", err)
	}
	id := fmt.Sprintf("box64-%d", time.Now().Unix())
	private := "files/" + id
	root := home + "/" + private

	staged, err := collectBox64Files(tests, dataFiles)
	if err != nil {
		return "", "", err
	}
	uid, gid, err := d.Owner("run-as", appPackage)
	if err != nil {
		return "", "", err
	}
	archive := filepath.Join(t.report, "inputs.tar")
	if err := writeTarFile(archive, uid, gid, func(b *tarBuilder) error {
		return b.addMappedFiles("box64", staged)
	}); err != nil {
		return "", "", err
	}
	defer func() { _ = os.Remove(archive) }()
	remote := "/data/local/tmp/" + id + ".tar"
	if _, err := d.Output("push", archive, remote); err != nil {
		return "", "", err
	}
	defer func() { _, _ = d.Output("shell", "rm", "-f", remote) }()

	directories := []string{"build", "proc", "sys", "dev", "tmp", "var/cache", "home"}
	for i := range directories {
		directories[i] = private + "/" + directories[i]
	}
	if _, err := d.runAs(append([]string{"mkdir", "-p"}, directories...)...); err != nil {
		return "", "", err
	}
	if _, err := d.runAs("tar", "xf", remote, "-C", private); err != nil {
		return "", "", err
	}
	if err := d.startMainActivity(); err != nil {
		return "", "", err
	}
	return root, id, nil
}

type box64Executor func(test box64Test, env []string) (rc int, timedOut bool, stdout []byte, err error)

// runBox64Tests executes every test in a Box64 manifest via execOne, verifies exact reference
// stdout, runs an optional postCheck (e.g. container leak check), and writes summary.json.
func (t *tool) runBox64Tests(
	label string,
	tests []box64Test,
	dataFiles map[string]string,
	execOne box64Executor,
	postCheck func([]box64Result) error,
) error {
	results := make([]box64Result, 0, len(tests))
	for _, test := range tests {
		refPath, ok := dataFiles[test.Reference]
		if !ok {
			return fmt.Errorf("%s: missing reference %s in @box64_src//:official_tests_data", test.Name, test.Reference)
		}
		reference, err := os.ReadFile(refPath)
		if err != nil {
			return err
		}
		env := append(slices.Clone(box64BaseEnv), test.Env...)
		started := time.Now()
		rc, timedOut, stdout, err := execOne(test, env)
		if err != nil {
			return err
		}
		elapsed := time.Since(started).Seconds()
		match := bytes.Equal(stdout, reference)
		okRun := rc == 0 && !timedOut && match
		fmt.Printf("%-28s exit=%d ref=%v %.2fs\n", test.Name, rc, match, elapsed)
		results = append(results, box64Result{
			Name:           test.Name,
			Passed:         okRun,
			Exit:           rc,
			ReferenceMatch: match,
			TimedOut:       timedOut,
			Seconds:        elapsed,
			Env:            test.Env,
		})
	}
	if postCheck != nil {
		if err := postCheck(results); err != nil {
			return err
		}
	}
	passed := 0
	for _, res := range results {
		if res.Passed {
			passed++
		}
	}
	if err := writeJSON(filepath.Join(t.report, "summary.json"), map[string]any{
		"passed": passed,
		"total":  len(results),
		"tests":  results,
	}); err != nil {
		return err
	}
	fmt.Printf("%s: %d/%d passed; results: %s\n", label, passed, len(results), t.report)
	if passed != len(results) {
		return exitCode(1)
	}
	return nil
}

func box64ContainerID(runID, testName string) string {
	return runID + "-" + strings.ToLower(strings.ReplaceAll(testName, "_", "-"))
}

func (t *tool) executeBox64Runsc(root, runID string, tests []box64Test, dataFiles map[string]string) error {
	cli := t.cli()
	logsRoot := filepath.Join(t.report, "logs")
	execOne := func(test box64Test, boxEnv []string) (int, bool, []byte, error) {
		testDir := filepath.Join(logsRoot, test.Name)
		if err := os.MkdirAll(testDir, 0o755); err != nil {
			return 0, false, nil, err
		}
		spec := map[string]any{
			"ociVersion": "1.0.2",
			"hostname":   "rosetta",
			"root":       map[string]string{"path": root},
			"process": map[string]any{
				"args": append([]string{"/box64/" + test.Program}, test.Args...),
				"env":  append([]string{"PATH=/bin", "HOME=/home"}, boxEnv...),
				"cwd":  "/build",
			},
			"mounts": []map[string]string{
				{"destination": "/proc", "type": "proc"},
				{"destination": "/sys", "type": "sysfs"},
				{"destination": "/dev", "type": "devtmpfs"},
				{"destination": "/tmp", "type": "tmpfs"},
			},
		}
		if err := writeJSON(filepath.Join(testDir, "config.json"), spec); err != nil {
			return 0, false, nil, err
		}
		id := box64ContainerID(runID, test.Name)
		argv := adb.RunscArgv(cli, t.serial, "run", "--bundle", testDir, id)
		cmd := exec.Command(argv[0], argv[1:]...)
		cmd.Env = box64Environment()
		var stdout, stderr bytes.Buffer
		cmd.Stdout, cmd.Stderr = &stdout, &stderr

		rc, timedOut := 1, false
		if err := cmd.Start(); err != nil {
			stderr.WriteString(err.Error())
		} else {
			rc, timedOut = waitUntil(cmd, time.Now().Add(10*time.Minute))
			if timedOut {
				rc = 124
			}
		}
		if err := os.WriteFile(filepath.Join(testDir, "stdout"), stdout.Bytes(), 0o644); err != nil {
			return 0, false, nil, err
		}
		if err := os.WriteFile(filepath.Join(testDir, "stderr"), stderr.Bytes(), 0o644); err != nil {
			return 0, false, nil, err
		}
		if rc != 0 {
			cleanupRunsc(cli, t.serial, id, box64Environment(), nil)
		}
		return rc, timedOut, stdout.Bytes(), nil
	}
	postCheck := func(results []box64Result) error {
		argv := adb.RunscArgv(cli, t.serial, "list", "--quiet")
		containers, err := exec.Command(argv[0], argv[1:]...).Output()
		if err != nil {
			return fmt.Errorf("runsc list: %w", err)
		}
		ids := strings.Split(string(containers), "\n")
		for i := range results {
			if slices.Contains(ids, box64ContainerID(runID, results[i].Name)) {
				results[i].Passed = false
			}
		}
		return nil
	}
	return t.runBox64Tests("Box64", tests, dataFiles, execOne, postCheck)
}
