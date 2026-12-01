package main

import (
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
)

func runRunscTests(t *tool, arguments []string) error {
	set := t.flags("-serial SERIAL -rootfs ANDROID_PATH [-run REGEX] [-gtest FILTER]")
	rootfs := set.String("rootfs", "", "existing Android rootfs with /bin/busybox")
	filter := set.String("run", "^TestAndroid", "go test -run expression for black-box tests in tests/rose")
	gtestFilter := set.String("gtest", "", "optional GoogleTest --gtest_filter for C++ rose-tests (default: AndroidIntegrationTest.* when -run is default)")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if t.serial == "" || *rootfs == "" || set.NArg() != 0 {
		return fmt.Errorf("runsc tests require -serial and -rootfs and take no positional arguments")
	}
	log, err := os.Create(filepath.Join(t.report, "runsc.log"))
	if err != nil {
		return err
	}
	defer log.Close()
	output := io.MultiWriter(log, os.Stdout)
	env := append(os.Environ(),
		"CGO_ENABLED=0",
		"ROSE_ANDROID_DEVICE="+t.serial,
		"ROSE_ANDROID_CLI="+t.cli(),
		"ROSE_ANDROID_ROOTFS="+*rootfs,
	)

	// Map legacy white-box test names transparently to the C++ rose-tests runner.
	whiteBox := *gtestFilter
	runGo := true
	if whiteBox == "" {
		re, err := regexp.Compile(*filter)
		if err != nil {
			return fmt.Errorf("invalid -run regex %q: %w", *filter, err)
		}
		var matched []string
		for goName, cppName := range map[string]string{
			"TestAndroidBindingCallbacks": "AndroidIntegrationTest.BindingCallbacks",
			"TestAndroidStartupRetry":     "AndroidIntegrationTest.StartupRetry",
			"TestAndroidInvalidBootstrap": "AndroidIntegrationTest.InvalidBootstrap",
		} {
			if re.MatchString(goName) {
				matched = append(matched, cppName)
			}
		}
		if len(matched) > 0 {
			whiteBox = strings.Join(matched, ":")
			// Skip Go run only when -run specifically targets white-box tests.
			if *filter != "^TestAndroid" && !re.MatchString("TestAndroidProvider") &&
				!re.MatchString("TestAndroidLifecycle") && !re.MatchString("TestAndroidExecDefaults") &&
				!re.MatchString("TestAndroidMetricServer") && !re.MatchString("TestAndroidPS") &&
				!re.MatchString("TestAndroidRestore") && !re.MatchString("TestAndroidSandboxExec") &&
				!re.MatchString("TestAndroidTrace") && !re.MatchString("TestAndroidWait") {
				runGo = false
			}
		}
	}

	if runGo {
		command := t.command("tests/rose", "go", "test", ".", "-run", *filter, "-count=1", "-timeout=10m", "-v")
		command.Env = env
		command.Stdout, command.Stderr = output, output
		if err := run(command); err != nil {
			return err
		}
	}
	if whiteBox != "" {
		argv := apeArgv(t.roseTests(), "--gtest_filter="+whiteBox)
		command := exec.Command(argv[0], argv[1:]...)
		command.Dir = t.root
		command.Env = env
		command.Stdout, command.Stderr = output, output
		if err := run(command); err != nil {
			return err
		}
	}
	return nil
}

// runGoTests cross-compiles every core package with tests and runs the binaries one by one,
// since most packages depend on linux/android gVisor code. Only the go:embed resource backend
// runs here: the assets API backend needs the APK's JVM and is verified through the APK.
func runGoTests(t *tool, arguments []string) error {
	set := t.flags("[-run REGEX] [-root]")
	filter := set.String("run", "", "go test -run expression")
	root := set.Bool("root", false, "run as root through `su 0` (userdebug devices); boot tests that chown through decorfs need it")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	list, err := t.goAndroid("list", "-f", "{{if or .TestGoFiles .XTestGoFiles}}{{.ImportPath}}{{end}}", "./...")
	if err != nil {
		return err
	}
	out, err := list.Output()
	if err != nil {
		return fmt.Errorf("go list: %w", err)
	}
	d, err := t.open()
	if err != nil {
		return err
	}
	defer d.close()
	failed := 0
	for _, pkg := range strings.Fields(string(out)) {
		name := strings.ReplaceAll(strings.TrimPrefix(pkg, "github.com/Android-Subsystem-for-Linux/rosetta/core/"), "/", "_") + ".test"
		binary := filepath.Join(t.report, name)
		build, err := t.goAndroid("test", "-c", "-o", binary, pkg)
		if err != nil {
			return err
		}
		if err := run(build); err != nil {
			fmt.Printf("BUILD FAIL %s: %v\n", pkg, err)
			failed++
			continue
		}
		if _, err := os.Stat(binary); err != nil {
			continue // no tests for the target platform
		}
		code, err := t.runGoTest(d, binary, name, *filter, *root)
		os.Remove(binary)
		if err != nil {
			return err
		}
		if code == 0 {
			fmt.Printf("ok   %s\n", pkg)
		} else {
			fmt.Printf("FAIL %s (exit %d); see %s.log\n", pkg, code, name)
			failed++
		}
	}
	return status(failed)
}

func (t *tool) runGoTest(d *device, binary, name, filter string, root bool) (int, error) {
	if err := d.push(binary, name); err != nil {
		return 0, err
	}
	defer d.output("shell", "rm", "-f", d.path(name))
	argv := []string{"./" + name, "-test.count=1"}
	if filter != "" {
		argv = append(argv, "-test.run", filter)
	}
	argv = append([]string{"env", "TMPDIR=" + d.dir, "timeout", "600"}, argv...)
	if root {
		argv = append([]string{"su", "0"}, argv...)
	}
	log, err := os.Create(filepath.Join(t.report, name+".log"))
	if err != nil {
		return 0, err
	}
	defer log.Close()
	return d.run([]string{"sh", "-c", "cd " + d.dir + " && " + quote(argv)}, log, log)
}
