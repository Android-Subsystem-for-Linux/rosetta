package main

import "fmt"

func runAudioTests(t *tool, arguments []string) error {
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
	return t.pushAndRunNative(nativeRunSpec{
		files:       []pushFile{{remote: "audio-tests", local: tests}},
		libConfig:   "android_release",
		androidLibs: []string{"//bazel/toolchains/ndk:libc++_shared_so", "//framework/oboe:liboboe_so"},
		buildCmd: func(d *device) []string {
			return append([]string{d.path("audio-tests"), "--test-threads=1", "--nocapture"}, set.Args()...)
		},
	})
}
