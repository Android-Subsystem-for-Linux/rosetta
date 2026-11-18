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
	return t.interop("queue_peer", "shim/tools/queue-tests", "zz_shim_queue_probe_",
		[]string{fmt.Sprintf("-rounds=%d", *rounds), "-reuse=" + *reuse, "-event=" + *event}, true)
}

// runSyscall serves the unmodified Go syscall thread with the Rust two-page peer.
func runSyscall(t *tool, arguments []string) error {
	if err := t.parse(t.flags(""), arguments); err != nil {
		return err
	}
	return t.interop("syscall_peer", "shim/tools/syscall-tests", "zz_shim_probe_", nil, false)
}

// interop builds a driver from cmd/main.go plus its systrap overlay and runs it against peer.
func (t *tool) interop(peerName, directory, prefix string, flags []string, emission bool) error {
	peer, err := t.example(peerName)
	if err != nil {
		return err
	}
	overlay, err := t.probeOverlay(filepath.Join(directory, "overlay"), prefix)
	if err != nil {
		return err
	}
	driver := filepath.Join(t.report, "probe")
	if err := t.goBuild(driver, true, overlay, filepath.Join(t.root, directory, "cmd/main.go")); err != nil {
		return err
	}
	defer os.Remove(driver)
	return t.runPeer(peer, driver, flags, emission)
}

// runControl checks the Rust control service against the Go client over real P2P and FDs.
func runControl(t *tool, arguments []string) error {
	if err := t.parse(t.flags(""), arguments); err != nil {
		return err
	}
	peer, err := t.example("control_peer")
	if err != nil {
		return err
	}
	driver := filepath.Join(t.report, "probe")
	if err := t.goBuild(driver, false, nil, "./cmd/control-probe"); err != nil {
		return err
	}
	defer os.Remove(driver)
	return t.runPeer(peer, driver, nil, false)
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
	argv := t.taskset(append(append([]string{d.path("probe")}, flags...), d.path("peer")))
	if emission {
		argv = append([]string{"env", "SHIM_EMIT_DIR=" + d.path("emission")}, argv...)
		if _, err := d.output("shell", "mkdir", d.path("emission")); err != nil {
			return err
		}
	}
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
	build := filepath.Join(t.report, "guest")
	header := filepath.Join(build, "include/shim_execution.h")
	if err := run(t.command("", "cargo", "run", "--quiet", "--locked",
		"--manifest-path", "shim/tools/xta64-bindings/Cargo.toml", "--", "header", header)); err != nil {
		return err
	}
	rootfs := filepath.Join(build, "rootfs")
	if err := os.MkdirAll(rootfs, 0o755); err != nil {
		return err
	}
	if err := run(t.command("", "zig", "cc", "-target", "aarch64-linux-musl", "-static", "-O2",
		"-Wall", "-Wextra", "-Werror", "-I", filepath.Dir(header),
		"shim/tests/guest/execution_device.c", "-o", filepath.Join(rootfs, "probe"))); err != nil {
		return err
	}
	return t.hostedOnce(rootfs, "/probe")
}

// runFloating checks the x87/MMX conversions built with the loader's glibc conditions.
func runFloating(t *tool, arguments []string) error {
	if err := t.parse(t.flags(""), arguments); err != nil {
		return err
	}
	rootfs := filepath.Join(t.report, "rootfs")
	if err := run(t.command("", "cargo", "run", "--quiet", "--locked",
		"--manifest-path", "xta64/tools/xta64-build/Cargo.toml", "--", "floating-test", rootfs)); err != nil {
		return err
	}
	libraries := filepath.Join(t.root, "core/assets/files/uncompressed/xta64/lib")
	for _, name := range []string{"ld-linux-aarch64.so.1", "libc.so.6"} {
		if err := link(filepath.Join(libraries, name), filepath.Join(rootfs, "lib", name)); err != nil {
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
