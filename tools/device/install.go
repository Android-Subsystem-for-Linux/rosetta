package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

func runInstall(t *tool, arguments []string) error {
	set := t.flags("[-release] [-test]")
	release := set.Bool("release", false, "build and install //app:rosetta_release instead of //app:rosetta_debug")
	withTest := set.Bool("test", false, "also build and install //app:rosetta_android_test")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	appTarget := "//app:rosetta_debug"
	if *release {
		appTarget = "//app:rosetta_release"
	}
	targets := []string{appTarget}
	if *withTest {
		targets = append(targets, "//app:rosetta_android_test")
	}
	outputs, _, err := t.bazelBuildOutputs("", targets...)
	if err != nil {
		return err
	}
	d := t.newDevice()
	for _, target := range targets {
		apk, err := firstTargetOutput(outputs, target)
		if err != nil {
			return err
		}
		if err := d.InstallAPK(apk, true); err != nil {
			return err
		}
		fmt.Printf("Installed %s\n", apk)
	}
	return nil
}

func runBaselineProfile(t *tool, arguments []string) error {
	set := t.flags("[-serial SERIAL]")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	const (
		appTarget   = "//app:rosetta_release"
		benchTarget = "//app/benchmark:benchmark_apk"
	)
	outputs, _, err := t.bazelBuildOutputs("", appTarget, benchTarget)
	if err != nil {
		return err
	}
	appApk, err := firstTargetOutput(outputs, appTarget)
	if err != nil {
		return err
	}
	benchApk, err := firstTargetOutput(outputs, benchTarget)
	if err != nil {
		return err
	}
	d := t.newDevice()
	if err := d.InstallAPK(appApk, true); err != nil {
		return err
	}
	if err := d.InstallAPK(benchApk, true); err != nil {
		return err
	}
	const remoteDir = "/sdcard/Android/media/com.github.asl.rosetta.baselineprofile"
	if _, err := d.Shell("rm", "-rf", remoteDir); err != nil {
		return fmt.Errorf("clear stale profiles in %s: %w", remoteDir, err)
	}
	logPath := filepath.Join(t.report, "baseline-profile.log")
	code, err := d.RunLogged(
		[]string{
			"am", "instrument", "-w",
			"-e", "class", "com.github.asl.rosetta.baselineprofile.BaselineProfileGenerator",
			"-e", "targetAppId", "com.github.asl.rosetta",
			"com.github.asl.rosetta.baselineprofile/androidx.test.runner.AndroidJUnitRunner",
		},
		logPath,
	)
	if err != nil {
		return err
	}
	if code != 0 {
		return fmt.Errorf("BaselineProfileGenerator exited with status %d, see %s", code, logPath)
	}
	if err := verifyJUnitOK(logPath); err != nil {
		return err
	}
	outDir := filepath.Join(t.root, "app/profiles")
	pulled, err := pullGeneratedProfiles(d, remoteDir, outDir)
	if err != nil {
		return err
	}
	fmt.Printf("Updated %d profile file(s) under %s\n", pulled, outDir)
	return nil
}

func pullGeneratedProfiles(d *device, remoteDir, outDir string) (int, error) {
	if err := os.MkdirAll(outDir, 0o755); err != nil {
		return 0, err
	}
	listing, err := d.Shell("ls", "-1", remoteDir)
	if err != nil {
		return 0, fmt.Errorf("list generated profiles in %s: %w", remoteDir, err)
	}
	var pulled int
	var hasBaseline, hasStartup bool
	for _, entry := range strings.Split(listing, "\n") {
		name := strings.TrimSpace(entry)
		switch {
		case strings.HasSuffix(name, "-baseline-prof.txt"):
			if _, err := d.Output("pull", remoteDir+"/"+name, filepath.Join(outDir, "baseline-prof.txt")); err != nil {
				return 0, err
			}
			hasBaseline = true
			pulled++
		case strings.HasSuffix(name, "-startup-prof.txt"):
			if _, err := d.Output("pull", remoteDir+"/"+name, filepath.Join(outDir, "startup-prof.txt")); err != nil {
				return 0, err
			}
			hasStartup = true
			pulled++
		}
	}
	if hasStartup && !hasBaseline {
		if err := copyFile(filepath.Join(outDir, "startup-prof.txt"), filepath.Join(outDir, "baseline-prof.txt"), 0o644); err != nil {
			return 0, err
		}
		pulled++
	}
	if pulled == 0 {
		return 0, fmt.Errorf("no generated profile files found under %s", remoteDir)
	}
	return pulled, nil
}
