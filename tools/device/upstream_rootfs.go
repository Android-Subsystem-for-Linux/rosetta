package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// stage replaces the app-private guest rootfs with the test binaries, their libraries and
// auxiliary programs, and BusyBox for the shell tools they call, then checks the copied ELFs.
func (r *upstreamRun) stage() error {
	uid, gid, err := r.d.Owner("run-as", appPackage)
	if err != nil {
		return fmt.Errorf("the product APK must be installed: %w", err)
	}
	local := filepath.Join(r.t.report, "rootfs.tar")
	defer func() { _ = os.Remove(local) }()
	if err := writeTarFile(local, uid, gid, r.archiveRootfs); err != nil {
		return err
	}
	if err := r.d.push(local, "rootfs.tar"); err != nil {
		return err
	}
	for _, step := range [][]string{
		{"rm", "-rf", r.private},
		{"mkdir", "-p", r.private},
		{"tar", "xf", r.d.path("rootfs.tar"), "-C", r.private},
	} {
		if _, err := r.d.runAs(step...); err != nil {
			return err
		}
	}
	// Small emulator disks do not hold a second copy of the suite for the whole run.
	if _, err := r.d.Output("shell", "rm", r.d.path("rootfs.tar")); err != nil {
		return err
	}
	binaries := make([]string, len(r.targets))
	for i, target := range r.targets {
		binaries[i] = r.private + "/bin/" + target
	}
	out, err := r.d.runAs(append([]string{"sha256sum"}, binaries...)...)
	if err != nil {
		return err
	}
	staged := map[string]string{}
	for _, line := range strings.Split(strings.TrimSpace(out), "\n") {
		if fields := strings.Fields(line); len(fields) == 2 {
			staged[filepath.Base(fields[1])] = fields[0]
		}
	}
	for _, target := range r.targets {
		if sum, _ := fileDigest(r.targetPath(target)); staged[target] != sum {
			return fmt.Errorf("staged %s differs from the original ELF", target)
		}
	}
	return writeJSON(filepath.Join(r.t.report, "staged-elf.json"), staged)
}

func (r *upstreamRun) archiveRootfs(a *tarBuilder) error {
	if err := a.directories("bin", "etc", "sbin", "usr", "usr/bin", "usr/lib", "lib", "lib/aarch64-linux-gnu",
		"lib/x86_64-linux-gnu", "lib64", "home", "root", "var", "out", "tmp", "proc", "sys", "dev",
		"_main", "_main/test", "_main/test/syscalls", "_main/test/syscalls/linux",
		"_main/test/syscalls/linux/rseq", "_main/test/cmd", "_main/test/cmd/test_app"); err != nil {
		return err
	}
	if err := a.addEtc(); err != nil {
		return err
	}
	busybox, err := resolveRunfile(rlocBusybox)
	if err != nil {
		return err
	}
	// execveat(AT_SYMLINK_NOFOLLOW) tests need /bin/echo to be a regular file.
	for _, name := range []string{"bin/busybox", "bin/echo"} {
		if err := a.copyFile(name, busybox); err != nil {
			return err
		}
	}
	for _, applet := range []string{"true", "false", "sleep", "sh", "cat", "uname", "ls", "stat", "touch", "mkdir",
		"rm", "cp", "mv", "readlink", "id"} {
		if _, provided := r.rootfsFiles["bin/"+applet]; provided {
			continue
		}
		if err := a.symlink("bin/"+applet, "busybox"); err != nil {
			return err
		}
	}
	if err := a.symlink("usr/bin/env", "../../bin/busybox"); err != nil {
		return err
	}
	for _, guestPath := range sortedMapKeys(r.rootfsFiles) {
		if err := a.copyFile(guestPath, r.rootfsFiles[guestPath]); err != nil {
			return err
		}
	}
	for _, guestPath := range sortedMapKeys(r.auxFiles) {
		if err := a.copyFile(guestPath, r.auxFiles[guestPath]); err != nil {
			return err
		}
	}
	for _, target := range r.targets {
		if err := a.copyFile("bin/"+target, r.targetPath(target)); err != nil {
			return err
		}
	}
	return nil
}
