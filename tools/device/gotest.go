package main

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/device/adb"
)

func runRunscTests(t *tool, arguments []string) error {
	set := t.flags("-serial SERIAL -rootfs ANDROID_PATH [-run REGEX]")
	rootfs := set.String("rootfs", "", "existing Android rootfs with /bin/busybox")
	filter := set.String("run", "^TestAndroid", "go test -run expression for black-box tests in tests/devtools")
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
	defer func() { _ = log.Close() }()
	bin, err := t.bazelBin()
	if err != nil {
		return err
	}
	output := io.MultiWriter(log, os.Stdout)
	args := []string{"test"}
	if t.bazelConfig != "" {
		args = append(args, "--config="+t.bazelConfig)
	}
	args = append(args,
		"--strategy=TestRunner=local",
		"//tests/devtools:devtools_integration_test",
		"--test_filter="+*filter,
		"--test_output=streamed",
		"--nocache_test_results",
		"--test_timeout=600",
		"--test_env=PATH",
		"--test_env=HOME",
		"--test_env=DEVTOOLS_ANDROID_DEVICE="+t.serial,
		"--test_env=DEVTOOLS_ANDROID_CLI="+t.cli(),
		"--test_env=DEVTOOLS_ANDROID_ROOTFS="+*rootfs,
	)
	command := t.command("", bin, args...)
	command.Stdout, command.Stderr = output, output
	return run(command)
}

// runGoTests cross-compiles every runtime/core/sentry go_test target via Bazel and runs the
// Android ARM64 binaries one by one on the device.
func runGoTests(t *tool, arguments []string) error {
	set := t.flags("[-run REGEX] [-root]")
	filter := set.String("run", "", "go test -run expression")
	root := set.Bool("root", false, "run as root through `su 0` (userdebug devices); boot tests that chown through decorfs need it")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	bin, err := t.bazelBin()
	if err != nil {
		return err
	}
	query := t.command("", bin, "query", "kind(go_test, //runtime/core/sentry/...)")
	out, err := query.Output()
	if err != nil {
		return fmt.Errorf("bazel query runtime/core/sentry go_test targets: %w", err)
	}
	targets := strings.Fields(string(out))
	if len(targets) == 0 {
		return fmt.Errorf("no go_test targets found under //runtime/core/sentry")
	}
	outputs, _, err := t.bazelBuildOutputs("android_debug", targets...)
	if err != nil {
		return err
	}
	d, err := t.open()
	if err != nil {
		return err
	}
	defer d.close()
	failed := 0
	for _, target := range targets {
		files := outputs[target]
		if len(files) == 0 {
			fmt.Printf("BUILD FAIL %s: no output binary\n", target)
			failed++
			continue
		}
		binary := files[0]
		name := strings.NewReplacer("//runtime/core/sentry/", "", "/", "_", ":", "_").Replace(target) + ".test"
		code, err := t.runGoTest(d, binary, name, *filter, *root)
		if err != nil {
			return err
		}
		if code == 0 {
			fmt.Printf("ok   %s\n", target)
		} else {
			fmt.Printf("FAIL %s (exit %d); see %s.log\n", target, code, name)
			failed++
		}
	}
	return status(failed)
}

func (t *tool) runGoTest(d *device, binary, name, filter string, root bool) (int, error) {
	if err := d.push(binary, name); err != nil {
		return 0, err
	}
	defer func() { _, _ = d.Output("shell", "rm", "-f", d.path(name)) }()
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
	defer func() { _ = log.Close() }()
	return d.Run([]string{"sh", "-c", "cd " + d.dir + " && " + adb.Quote(argv)}, log, log)
}
