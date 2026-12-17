package main

import (
	"fmt"
	"os"
	"path/filepath"
	"time"
)

// runX64Inputs assembles a rootfs with the xta64 loader at /boot, Box64's dynamic test01
// at /dynamic and the raw guest programs; with -official (or -manifest) it adds the official Box64 tests.
// The A64 glibc closure comes from the runtime mount at /mnt/asl as in the product.
func runX64Inputs(t *tool, arguments []string) error {
	set := t.flags("[-output DIR] [-official] [-manifest FILE]")
	output := set.String("output", "tests/build/xta64", "directory that receives rootfs/")
	official := set.Bool("official", false, "include @box64_src//:official_tests_manifest programs and x64lib")
	manifest := set.String("manifest", "", "custom Box64 manifest JSON; also copies its test programs and x64lib")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	rootfs := filepath.Join(t.path(*output), "rootfs")
	if err := os.RemoveAll(rootfs); err != nil {
		return err
	}
	outputs, _, err := t.bazelBuildOutputs(
		"",
		"//guest/xta64:boot",
		"//guest/xta64/tests/guest:all_probes",
		"@box64_src//:official_tests_manifest",
		"@box64_src//:official_tests_data",
	)
	if err != nil {
		return err
	}
	bootElf, err := firstTargetOutput(outputs, "//guest/xta64:boot")
	if err != nil {
		return err
	}
	if err := copyFile(bootElf, filepath.Join(rootfs, "boot"), 0o755); err != nil {
		return err
	}
	dataPaths, err := targetOutputs(outputs, "@box64_src//:official_tests_data")
	if err != nil {
		return err
	}
	dataFiles := indexBox64Data(dataPaths)
	test01, ok := dataFiles["tests/test01"]
	if !ok {
		return fmt.Errorf("missing tests/test01 in @box64_src//:official_tests_data")
	}
	if err := copyFile(test01, filepath.Join(rootfs, "dynamic"), 0o755); err != nil {
		return err
	}
	for _, probe := range outputs["//guest/xta64/tests/guest:all_probes"] {
		if err := copyFile(probe, filepath.Join(rootfs, filepath.Base(probe)), 0o755); err != nil {
			return err
		}
	}
	if *official || *manifest != "" {
		manifestPath := t.path(*manifest)
		if *manifest == "" {
			manifestPath, err = firstTargetOutput(outputs, "@box64_src//:official_tests_manifest")
			if err != nil {
				return err
			}
		}
		tests, err := readBox64Manifest(manifestPath)
		if err != nil {
			return err
		}
		staged, err := collectBox64Files(tests, dataFiles)
		if err != nil {
			return err
		}
		for _, rel := range sortedMapKeys(staged) {
			if err := copyFile(staged[rel], filepath.Join(rootfs, "box64", filepath.FromSlash(rel)), 0o755); err != nil {
				return err
			}
		}
	}
	fmt.Println(rootfs)
	return nil
}

// runBox64Suite runs every official manifest test serially with the upstream environment and
// compares the guest stdout byte for byte with the reference output through hosted runs.
func runBox64Suite(t *tool, arguments []string) error {
	set := t.flags("-rootfs DIR [-manifest FILE]")
	manifest := set.String("manifest", "", "optional Box64 manifest JSON (default @box64_src//:official_tests_manifest)")
	rootfs := set.String("rootfs", "", "rootfs from x64-inputs -official")
	timeout := set.Duration("timeout", 2*time.Minute, "per-test driver deadline")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	_, tests, dataFiles, err := t.loadBox64Suite()
	if err != nil {
		return err
	}
	if *manifest != "" {
		if tests, err = readBox64Manifest(t.path(*manifest)); err != nil {
			return err
		}
	}
	h, err := t.prepareHosted(t.path(*rootfs), "", false)
	if err != nil {
		return err
	}
	defer h.d.close()
	execOne := func(test box64Test, boxEnv []string) (int, bool, []byte, error) {
		report := filepath.Join(t.report, test.Name)
		code, err := h.run(report, hostedRun{
			data:        "data-" + test.Name,
			environment: append([]string{"BOX64_LD_LIBRARY_PATH=/box64/x64lib"}, boxEnv...),
			timeout:     *timeout,
			argv:        append([]string{"/boot", "/box64/" + test.Program}, test.Args...),
		})
		if err != nil {
			return 0, false, nil, err
		}
		stdout, _ := os.ReadFile(filepath.Join(report, "guest.stdout"))
		return code, false, stdout, nil
	}
	return t.runBox64Tests("Box64 hosted", tests, dataFiles, execOne, nil)
}
