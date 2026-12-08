package main

import (
	"fmt"
	"os"
	"path/filepath"
)

// runQueue round-trips the unmodified Go context queue with the Rust queue peer.
func runQueue(t *tool, arguments []string) error {
	set := t.flags("[-reuse released|state] [-rounds N] [-event syscall|read|write|interrupt]")
	reuse := set.String("reuse", "released", "released waits for the ThreadID to return; state reuses slot 0 at completion")
	rounds := set.Int("rounds", 16390, "producer/resume count; 16390 crosses the uint32 ticket wrap")
	event := set.String("event", "syscall", "syscall, read, write or interrupt")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	return t.interop("//runtime/core/shim:queue_peer", "//tests/shim-device/queue-tests:queue_probe",
		[]string{fmt.Sprintf("-rounds=%d", *rounds), "-reuse=" + *reuse, "-event=" + *event}, true)
}

// runSyscall serves the unmodified Go syscall thread with the Rust two-page peer.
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

// runControl checks the Rust control service against the Go client over real P2P and FDs.
func runControl(t *tool, arguments []string) error {
	if err := t.parse(t.flags(""), arguments); err != nil {
		return err
	}
	return t.interop("//runtime/core/shim:control_peer", "//runtime/core/sentry/cmd/control-probe:control-probe", nil, false)
}

func (t *tool) runPeer(peer, driver string, flags []string, emission bool) error {
	if err := t.recordDigests(peer, driver); err != nil {
		return err
	}
	d, err := t.open()
	if err != nil {
		return err
	}
	defer d.close()
	if err := d.push(peer, "peer"); err != nil {
		return err
	}
	if err := d.push(driver, "probe"); err != nil {
		return err
	}
	if err := t.pushAndroidLibs(d, "android_release", "//framework/mimalloc:libmimalloc_so"); err != nil {
		return err
	}
	envArgs := []string{"env", "LD_LIBRARY_PATH=" + d.dir}
	if emission {
		envArgs = append(envArgs, "SHIM_EMIT_DIR="+d.path("emission"))
		if _, err := d.output("shell", "mkdir", d.path("emission")); err != nil {
			return err
		}
	}
	argv := append(envArgs, t.taskset(append(append([]string{d.path("probe")}, flags...), d.path("peer")))...)
	code, err := d.runLogged(argv, filepath.Join(t.report, "device.log"))
	if err != nil {
		return err
	}
	if emission {
		if err := t.retrieveEmission(d, true); err != nil {
			return err
		}
	}
	return status(code)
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
	for _, name := range []string{"ld-linux-aarch64.so.1", "libc.so.6"} {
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

// link places an existing file into a rootfs being assembled without copying its bytes.
func link(source, destination string) error {
	if err := os.MkdirAll(filepath.Dir(destination), 0o755); err != nil {
		return err
	}
	_ = os.Remove(destination)
	return os.Link(source, destination)
}
