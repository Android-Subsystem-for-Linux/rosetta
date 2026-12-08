package main

import (
	"fmt"
	"path/filepath"
)

func audioTests(pkg string) func(*tool, []string) error {
	return func(t *tool, arguments []string) error {
		set := t.flags("[-binary FILE] [-- TEST_ARGS]")
		binary := set.String("binary", "", "use an already built Android audio test executable")
		if err := t.parse(set, arguments); err != nil {
			return err
		}
		if t.serial == "" {
			return fmt.Errorf("%s requires -serial", t.name)
		}
		tests := t.path(*binary)
		if *binary == "" {
			var err error
			tests, err = t.bazelBuildSingle("android_release", "//runtime/audio/native:audio_oboe_device_test")
			if err != nil {
				return err
			}
		}
		if err := t.recordDigests(tests); err != nil {
			return err
		}
		d, err := t.open()
		if err != nil {
			return err
		}
		defer d.close()
		if err := d.push(tests, "audio-tests"); err != nil {
			return err
		}
		if err := t.pushAndroidLibs(d, "android_release",
			"//bazel/toolchains/ndk:libc++_shared_so",
			"//framework/mimalloc:libmimalloc_so",
			"//runtime/audio/native:liboboe_so",
		); err != nil {
			return err
		}
		argv := append(
			[]string{"env", "LD_LIBRARY_PATH=" + d.dir},
			t.taskset([]string{d.path("audio-tests"), "--test-threads=1", "--nocapture"})...,
		)
		code, err := d.runLogged(append(argv, set.Args()...), filepath.Join(t.report, "device.log"))
		if err != nil {
			return err
		}
		return status(code)
	}
}
