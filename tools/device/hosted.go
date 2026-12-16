package main

import (
	"archive/tar"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"time"
)

// hosted is a device directory holding the Rust peer, the Go driver and an unpacked rootfs.
type hosted struct {
	t *tool
	d *device
}

// hostedRun selects one driver process; restore runs in a second process so that the
// checkpoint image is the only state carried across.
type hostedRun struct {
	prefix      string // report and output file prefix
	data        string // Sentry data directory; restore reuses the checkpointed one
	environment []string
	timeout     time.Duration
	extra       []string
	argv        []string
}

// runHosted runs one guest program through the Go Sentry, decorfs and the shim executor.
func runHosted(t *tool, arguments []string) error {
	set := t.flags("-rootfs DIR [flags] -- /guest/program [args]")
	rootfs := set.String("rootfs", "", "ordinary guest rootfs prepared by the caller")
	remote := set.String("remote-dir", "", "reuse and keep this /data/local/tmp directory, including Sentry data")
	timeout := set.Duration("timeout", 0, "child cancellation and guest wait deadline (driver default 60s)")
	checkpoint := set.Duration("checkpoint", 0, "checkpoint after this delay, then restore in a new driver")
	emission := set.Bool("emission", false, "build the emission feature and keep the captured artifacts")
	var environment values
	set.Var(&environment, "env", "guest NAME=VALUE; repeatable")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if *rootfs == "" || set.NArg() == 0 {
		set.Usage()
		return exitCode(2)
	}
	h, err := t.prepareHosted(t.path(*rootfs), *remote, *emission)
	if err != nil {
		return err
	}
	if *remote == "" {
		defer h.d.close()
	}
	if *emission {
		environment = append(environment, "SHIM_EMIT_DIR="+h.d.path("emission"))
	}
	run := hostedRun{data: "data", environment: environment, timeout: *timeout, argv: set.Args()}
	if *checkpoint > 0 {
		run.extra = []string{"-checkpoint", h.d.path("checkpoint"), "-checkpoint-after", checkpoint.String()}
	}
	code, err := h.run(t.report, run)
	if err == nil && code == 0 && *checkpoint > 0 {
		run.prefix, run.extra = "restore-", []string{"-restore", h.d.path("checkpoint")}
		code, err = h.run(t.report, run)
	}
	if err != nil {
		return err
	}
	if *emission {
		if err := t.retrieveEmission(h.d, false); err != nil {
			return err
		}
	}
	return status(code)
}

// prepareHosted builds the peer and driver and unpacks rootfs on the device.
func (t *tool) prepareHosted(rootfs, remote string, emission bool) (*hosted, error) {
	peerTarget := "//runtime/core/shim:hosted_peer"
	if emission {
		peerTarget = "//runtime/core/shim:hosted_peer_emission"
	}
	peer, err := t.bazelBuildSingle("android_release", peerTarget)
	if err != nil {
		return nil, err
	}
	driver, err := t.bazelBuildSingle("android_release", "//tests/shim-device/hosted-tests:hosted_probe")
	if err != nil {
		return nil, err
	}
	if err := t.recordDigests(peer, driver); err != nil {
		return nil, err
	}
	d := &device{serial: t.serial, dir: remote}
	if remote == "" {
		if d, err = t.open(); err != nil {
			return nil, err
		}
	} else if _, err := d.output("shell", "mkdir", "-p", remote); err != nil {
		return nil, err
	}
	if err := t.unpack(d, peer, driver, rootfs); err != nil {
		if remote == "" {
			d.close()
		}
		return nil, err
	}
	return &hosted{t: t, d: d}, nil
}

func (t *tool) unpack(d *device, peer, driver, rootfs string) error {
	uid, gid, err := d.owner()
	if err != nil {
		return err
	}
	archive := filepath.Join(t.report, "rootfs.tar")
	if err := packRootfs(rootfs, archive, uid, gid); err != nil {
		return err
	}
	defer func() { _ = os.Remove(archive) }()
	for name, local := range map[string]string{"hosted_peer": peer, "hosted-probe": driver, "rootfs.tar": archive} {
		if err := d.push(local, name); err != nil {
			return err
		}
	}
	if err := t.pushAndroidLibs(d, "android_release", "//framework/mimalloc:libmimalloc_so", "//framework/zstd:libzstd_so"); err != nil {
		return err
	}
	_, err = d.output("shell", "cd "+d.dir+" && mkdir -p rootfs && tar -xpf rootfs.tar -C rootfs && rm rootfs.tar")
	return err
}

// run starts one driver process and pulls its outputs into report with the run's prefix.
func (h *hosted) run(report string, r hostedRun) (int, error) {
	d := h.d
	argv := []string{d.path("hosted-probe"), "-peer", d.path("hosted_peer"), "-rootfs", d.path("rootfs"),
		"-data-dir", d.path(r.data), "-result", d.path(r.prefix + "result.json"),
		"-log", d.path(r.prefix + "hosted.log"), "-stdout", d.path(r.prefix + "guest.stdout"),
		"-stderr", d.path(r.prefix + "guest.stderr")}
	for _, value := range r.environment {
		argv = append(argv, "-env", value)
	}
	if r.timeout > 0 {
		argv = append(argv, "-timeout", r.timeout.String())
	}
	argv = append(append(argv, r.extra...), "--")
	argv = h.t.taskset(append(argv, r.argv...))
	envArgs := append([]string{"env", "LD_LIBRARY_PATH=" + d.dir}, r.environment...)
	argv = append(envArgs, argv...)
	if err := os.MkdirAll(report, 0o755); err != nil {
		return 0, err
	}
	if _, err := d.output("shell", "mkdir", "-p", d.path(r.data)); err != nil {
		return 0, err
	}
	stdout, err := os.Create(filepath.Join(report, r.prefix+"adb.log"))
	if err != nil {
		return 0, err
	}
	defer func() { _ = stdout.Close() }()
	code, err := d.run(argv, stdout, stdout)
	if err != nil {
		return 0, err
	}
	for _, name := range []string{"result.json", "hosted.log", "guest.stdout", "guest.stderr"} {
		// A driver that fails early leaves some of these unwritten.
		_ = d.pull(r.prefix+name, filepath.Join(report, r.prefix+name))
	}
	for _, name := range []string{"hosted.log", "result.json"} {
		if data, err := os.ReadFile(filepath.Join(report, r.prefix+name)); err == nil {
			_, _ = os.Stdout.Write(data)
		}
	}
	fmt.Printf("%sexit=%d\n", r.prefix, code)
	return code, nil
}

// packRootfs writes the tree as one archive so that links and modes survive the transfer
// and adb never has to create absolute symlinks itself.
func packRootfs(root, archive string, uid, gid int) error {
	file, err := os.Create(archive)
	if err != nil {
		return err
	}
	defer func() { _ = file.Close() }()
	writer := tar.NewWriter(file)
	err = filepath.WalkDir(root, func(path string, entry fs.DirEntry, err error) error {
		if err != nil || path == root {
			return err
		}
		info, err := entry.Info()
		if err != nil {
			return err
		}
		link := ""
		if info.Mode()&fs.ModeSymlink != 0 {
			if link, err = os.Readlink(path); err != nil {
				return err
			}
		}
		header, err := tar.FileInfoHeader(info, link)
		if err != nil {
			return err
		}
		relative, err := filepath.Rel(root, path)
		if err != nil {
			return err
		}
		header.Name = filepath.ToSlash(relative)
		if entry.IsDir() {
			header.Name += "/"
		}
		header.Uid, header.Gid, header.Uname, header.Gname = uid, gid, "", ""
		if err := writer.WriteHeader(header); err != nil {
			return err
		}
		if !info.Mode().IsRegular() {
			return nil
		}
		source, err := os.Open(path)
		if err != nil {
			return err
		}
		defer func() { _ = source.Close() }()
		_, err = io.Copy(writer, source)
		return err
	})
	if err != nil {
		return err
	}
	return writer.Close()
}
