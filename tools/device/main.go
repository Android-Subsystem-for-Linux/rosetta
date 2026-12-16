// Command device builds device test inputs via Bazel and runs them on an Android device over adb.
//
// It is started by `bazel run //tools/device -- COMMAND [flags]`.
// Nothing is installed: every command works in a temporary /data/local/tmp directory that
// is removed afterwards, and reports go to tests/build/reports/.
package main

import (
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"time"
)

type command struct {
	usage string
	run   func(*tool, []string) error
}

var commands = map[string]command{
	"audio-oboe":       {"the Android Oboe output tests", runAudioTests},
	"shim":             {"shim library tests on the device", runShim},
	"hosted":           {"an ordinary rootfs program through Go Sentry and the shim executor", runHosted},
	"queue":            {"the Go context queue against the Rust queue peer", runQueue},
	"syscall":          {"the Go syscall thread against the Rust syscall peer", runSyscall},
	"execution":        {"the /dev/shim execution entry through a static A64 guest", runExecution},
	"floating":         {"the xta64 x87/MMX conversion probe", runFloating},
	"x64-inputs":       {"build the xta64 loader and raw x64 guest programs into a rootfs", runX64Inputs},
	"box64":            {"the official Box64 tests through the installed APK and runsc", runBox64},
	"box64-suite":      {"the official Box64 tests of a manifest through hosted runs", runBox64Suite},
	"go":               {"core Go package tests on the device", runGoTests},
	"runsc":            {"host devtools/runsc integration tests against the installed APK", runRunscTests},
	"install":          {"build and install the debug/release APK (and optional test APK) via Bazel + adb", runInstall},
	"baseline-profile": {"collect ART Baseline & Startup Profiles into app/profiles/ on a connected device", runBaselineProfile},
	"instrument":       {"run a JUnit class or method from the installed Android test APK", runInstrumentation},
	"upstream":         {"the original gVisor syscall tests through the installed APK and runsc", runUpstream},
	"upstream-build": {"build the original gVisor syscall tests in a Linux container; no device",
		runUpstreamBuild},
	"upstream-compare": {"check a baseline against a reference run and the historical pass sets; no device",
		runUpstreamCompare},
	"ntsync":       {"the Linux ntsync selftests and contract tests through the installed APK", runNtsync},
	"ntsync-build": {"build the pinned Linux ntsync selftests in the upstream image; no device", runNtsyncBuild},
	"box64bench":   {"the shared C benchmark on native A64, native Box64 and the installed APK", runBox64Bench},
	"box64bench-build": {"build the box64bench ELFs and the native Box64 control; no device",
		runBox64BenchBuild},
	"cpubench":         {"public CPU benchmarks on native A64, native Box64 and shim Hosted peers", runCPUBench},
	"cpubench-build":   {"fetch and build the pinned public CPU benchmarks; no device", runCPUBenchBuild},
	"a64bench":         {"the a64bench DBT kernels natively and in a container of the installed APK", runA64Bench},
	"a64bench-compare": {"compare native and container a64bench JSONL of one ELF; no device", runA64BenchCompare},
	"a64dispatch":      {"standalone AArch64 control-flow candidates; no APK", runA64Dispatch},
	"gfxbench":         {"the gfxbench graphics suite natively and in a display container", runGfxBench},
	"gfxbench-compare": {"compare baseline and candidate gfxbench JSONL against regression gates; no device", runGfxBenchCompare},
	"gfxmark":          {"public glmark2 and vkmark suites natively and in a display container", runGfxMark},
}

func main() {
	if filepath.Base(os.Args[0]) == "box64" {
		if err := box64Guest(os.Args[1:]); err != nil {
			fail(err)
		}
		return
	}
	if len(os.Args) < 2 || commands[os.Args[1]].run == nil {
		names := make([]string, 0, len(commands))
		for name := range commands {
			names = append(names, name)
		}
		sort.Strings(names)
		fmt.Fprintln(os.Stderr, "usage: bazel run //tools/device -- COMMAND [flags]")
		for _, name := range names {
			fmt.Fprintf(os.Stderr, "  %-17s %s\n", name, commands[name].usage)
		}
		os.Exit(2)
	}
	root := os.Getenv("BUILD_WORKSPACE_DIRECTORY")
	if root == "" {
		var err error
		if root, err = filepath.Abs("../.."); err != nil {
			fail(err)
		}
	}
	t := &tool{root: root, name: os.Args[1]}
	if err := commands[os.Args[1]].run(t, os.Args[2:]); err != nil {
		fail(err)
	}
}

func fail(err error) {
	if code, ok := err.(exitCode); ok {
		os.Exit(int(code))
	}
	fmt.Fprintln(os.Stderr, "device:", err)
	os.Exit(1)
}

// exitCode passes the status of the program under test through as the tool's own.
type exitCode int

func (e exitCode) Error() string { return fmt.Sprintf("exit status %d", int(e)) }

func status(code int) error {
	if code == 0 {
		return nil
	}
	return exitCode(code)
}

type tool struct {
	root, name    string
	serial        string
	report        string
	mask          string
	bazelConfig   string
	resolvedBazel string
}

// flags registers the options every command shares.
func (t *tool) flags(usage string) *flag.FlagSet {
	set := flag.NewFlagSet(t.name, flag.ExitOnError)
	set.Usage = func() {
		fmt.Fprintf(os.Stderr, "usage: %s %s\n", t.name, usage)
		set.PrintDefaults()
	}
	set.StringVar(&t.serial, "serial", os.Getenv("ANDROID_SERIAL"), "adb device serial")
	set.StringVar(&t.report, "report", "", "report directory (default tests/build/reports/COMMAND-TIME)")
	set.StringVar(&t.mask, "mask", "", "hexadecimal CPU affinity mask for taskset")
	set.StringVar(&t.bazelConfig, "bazel-config", defaultBazelConfig,
		"Bazel --config profile for inner builds (e.g. local, rbe)")
	return set
}

// parse parses flags and prepares the report directory.
func (t *tool) parse(set *flag.FlagSet, arguments []string) error {
	if err := set.Parse(arguments); err != nil {
		return err
	}
	if t.mask != "" && strings.Trim(t.mask, "0123456789abcdefABCDEF") != "" {
		return fmt.Errorf("-mask %q is not hexadecimal", t.mask)
	}
	if t.report == "" {
		t.report = filepath.Join("tests/build/reports", t.name+"-"+time.Now().Format("20060102-150405"))
	}
	t.report = t.path(t.report)
	return os.MkdirAll(t.report, 0o755)
}

// path resolves a user path against the repository root.
func (t *tool) path(name string) string {
	if filepath.IsAbs(name) {
		return name
	}
	return filepath.Join(t.root, name)
}

// cli is the single Fat APE host CLI that every device command runs through.
func (t *tool) cli() string {
	if p, err := resolveRunfile(rlocDevtools); err == nil {
		return p
	}
	return filepath.Join(t.root, "bazel-bin/devtools/cli/devtools")
}

// apeArgv builds a cross-platform command line for a Fat APE executable without requiring binfmt_misc.
func apeArgv(binary string, arguments ...string) []string {
	if runtime.GOOS == "windows" {
		return append([]string{binary}, arguments...)
	}
	return append([]string{"/bin/sh", binary}, arguments...)
}

// runscArgv is the command line that runs one runsc command of a device.
func runscArgv(cli, serial string, arguments ...string) []string {
	return apeArgv(cli, append([]string{"--device", serial, "runsc"}, arguments...)...)
}

// taskset prefixes a device command with the CPU mask when one is given.
func (t *tool) taskset(argv []string) []string {
	if t.mask == "" {
		return argv
	}
	return append([]string{"taskset", t.mask}, argv...)
}

// values collects a repeatable flag.
type values []string

func (v *values) String() string { return strings.Join(*v, " ") }

func (v *values) Set(value string) error {
	if name, _, ok := strings.Cut(value, "="); !ok || name == "" {
		return fmt.Errorf("%q is not NAME=VALUE", value)
	}
	*v = append(*v, value)
	return nil
}
