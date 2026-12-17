package main

import (
	"fmt"
	"path/filepath"
)

// runQueue round-trips the Go asl DispatchQueue and ContextSlot with the Rust queue peer.
func runQueue(t *tool, arguments []string) error {
	set := t.flags("[-reuse released|state|affine] [-rounds N] [-event syscall|read|write|interrupt]")
	reuse := set.String("reuse", "released", "released: detached across slots; state: detached reusing slot 0; affine: affine handover on slot 0")
	rounds := set.Int("rounds", 16390, "producer/resume count; 16390 crosses the uint32 ticket wrap")
	event := set.String("event", "syscall", "syscall, read, write or interrupt")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	return t.interop("//runtime/core/shim:queue_peer", "//tests/shim-device/queue-tests:queue_probe",
		[]string{fmt.Sprintf("-rounds=%d", *rounds), "-reuse=" + *reuse, "-event=" + *event}, true)
}

// runSyscall serves the Go asl mappingChannel with the Rust two-page peer.
func runSyscall(t *tool, arguments []string) error {
	if err := t.parse(t.flags(""), arguments); err != nil {
		return err
	}
	return t.interop("//runtime/core/shim:syscall_peer", "//tests/shim-device/syscall-tests:syscall_probe", nil, false)
}

// interop builds a Bazel peer and driver target and runs them together on the device.
func (t *tool) interop(peerTarget, driverTarget string, flags []string, emission bool) error {
	peer, err := t.bazelBuildSingle("android_release", peerTarget)
	if err != nil {
		return err
	}
	driver, err := t.bazelBuildSingle("android_release", driverTarget)
	if err != nil {
		return err
	}
	return t.runPeer(peer, driver, flags, emission)
}

func (t *tool) runPeer(peer, driver string, flags []string, emission bool) error {
	return t.pushAndRunNative(nativeRunSpec{
		files:       []pushFile{{remote: "peer", local: peer}, {remote: "probe", local: driver}},
		libConfig:   "android_release",
		androidLibs: []string{"//framework/mimalloc:libmimalloc_so", "//framework/zstd:libzstd_so"},
		buildCmd: func(d *device) []string {
			cmdArgs := append([]string{d.path("probe")}, flags...)
			return append(cmdArgs, d.path("peer"))
		},
		emission:  emission,
		mkdirEmit: emission,
	})
}

// runExecution runs a static A64 client of /dev/shim through the hosted path.
func runExecution(t *tool, arguments []string) error {
	set := t.flags("")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	probe, err := t.bazelBuildSingle("", "//runtime/core/shim:execution_probe")
	if err != nil {
		return err
	}
	rootfs := filepath.Join(t.report, "guest/rootfs")
	if err := copyFile(probe, filepath.Join(rootfs, "probe"), 0o755); err != nil {
		return err
	}
	return t.hostedOnce(rootfs, "/probe")
}

// runFloating checks the x87/MMX conversions built with the loader's glibc conditions.
func runFloating(t *tool, arguments []string) error {
	if err := t.parse(t.flags(""), arguments); err != nil {
		return err
	}
	binary, err := t.bazelBuildSingle("", "//guest/xta64:xta64_floating_test")
	if err != nil {
		return err
	}
	libcPath, err := resolveRunfile(rlocGuestLibc)
	if err != nil {
		return err
	}
	libraries := filepath.Dir(libcPath)
	rootfs := filepath.Join(t.report, "rootfs")
	if err := copyFile(binary, filepath.Join(rootfs, "xta64_floating_test"), 0o755); err != nil {
		return err
	}
	for _, name := range []string{"ld-linux-aarch64.so.1", "libc.so.6", "libgcc_s.so.1"} {
		if err := copyFile(filepath.Join(libraries, name), filepath.Join(rootfs, "lib", name), 0o755); err != nil {
			return err
		}
	}
	return t.hostedOnce(rootfs, "/xta64_floating_test")
}

// hostedOnce runs one program from rootfs and removes the device directory afterwards.
func (t *tool) hostedOnce(rootfs string, argv ...string) error {
	h, err := t.prepareHosted(rootfs, "", false)
	if err != nil {
		return err
	}
	defer h.d.close()
	code, err := h.run(t.report, hostedRun{data: "data", argv: argv})
	if err != nil {
		return err
	}
	return status(code)
}
