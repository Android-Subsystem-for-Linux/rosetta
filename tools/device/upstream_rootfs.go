package main

import (
	"archive/tar"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

// The minimal ordinary Linux root the syscall tests expect besides their own binaries.
var upstreamEtc = map[string]string{
	"passwd":        "root:x:0:0:root:/root:/bin/sh\nnobody:x:65534:65534:nobody:/nonexistent:/bin/false\n",
	"group":         "root:x:0:\nnogroup:x:65534:\n",
	"hosts":         "127.0.0.1 localhost\n::1 localhost\n",
	"nsswitch.conf": "passwd: files\ngroup: files\nhosts: files dns\n",
}

// rootfsArchive collects the guest rootfs as one tar, owned by the app user that extracts it.
type rootfsArchive struct {
	writer   *tar.Writer
	uid, gid int
}

func (a *rootfsArchive) entry(header *tar.Header) error {
	header.Uid, header.Gid, header.ModTime = a.uid, a.gid, time.Unix(0, 0)
	return a.writer.WriteHeader(header)
}

func (a *rootfsArchive) directories(names ...string) error {
	for _, name := range names {
		if err := a.entry(&tar.Header{Typeflag: tar.TypeDir, Name: name + "/", Mode: 0o755}); err != nil {
			return err
		}
	}
	return nil
}

func (a *rootfsArchive) file(name string, data []byte, mode int64) error {
	if err := a.entry(&tar.Header{Typeflag: tar.TypeReg, Name: name, Mode: mode, Size: int64(len(data))}); err != nil {
		return err
	}
	_, err := a.writer.Write(data)
	return err
}

func (a *rootfsArchive) copy(name, path string, mode int64) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	return a.file(name, data, mode)
}

func (a *rootfsArchive) symlink(name, target string) error {
	return a.entry(&tar.Header{Typeflag: tar.TypeSymlink, Name: name, Linkname: target, Mode: 0o777})
}

// stage replaces the app-private guest rootfs with the test binaries, their libraries and
// auxiliary programs, and BusyBox for the shell tools they call, then checks the copied ELFs.
func (r *upstreamRun) stage() error {
	uid, gid, err := r.d.owner("run-as", appPackage)
	if err != nil {
		return fmt.Errorf("the product APK must be installed: %w", err)
	}
	local := filepath.Join(r.t.report, "rootfs.tar")
	file, err := os.Create(local)
	if err != nil {
		return err
	}
	defer os.Remove(local)
	archive := &rootfsArchive{writer: tar.NewWriter(file), uid: uid, gid: gid}
	err = r.archiveRootfs(archive)
	if closeErr := archive.writer.Close(); err == nil {
		err = closeErr
	}
	if closeErr := file.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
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
		if _, err := r.d.runAs(appPackage, step...); err != nil {
			return err
		}
	}
	// Small emulator disks do not hold a second copy of the suite for the whole run.
	if _, err := r.d.output("shell", "rm", r.d.path("rootfs.tar")); err != nil {
		return err
	}
	binaries := make([]string, len(r.targets))
	for i, target := range r.targets {
		binaries[i] = r.private + "/bin/" + target
	}
	out, err := r.d.runAs(appPackage, append([]string{"sha256sum"}, binaries...)...)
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

func (r *upstreamRun) archiveRootfs(a *rootfsArchive) error {
	if err := a.directories("bin", "etc", "sbin", "usr", "usr/bin", "usr/lib", "lib", "lib/aarch64-linux-gnu",
		"lib/x86_64-linux-gnu", "lib64", "home", "root", "var", "out", "tmp", "proc", "sys", "dev",
		"_main", "_main/test", "_main/test/syscalls", "_main/test/syscalls/linux",
		"_main/test/syscalls/linux/rseq", "_main/test/cmd", "_main/test/cmd/test_app"); err != nil {
		return err
	}
	for _, name := range sortedMapKeys(upstreamEtc) {
		if err := a.file("etc/"+name, []byte(upstreamEtc[name]), 0o644); err != nil {
			return err
		}
	}
	busybox, err := resolveRunfile(rlocBusybox)
	if err != nil {
		return err
	}
	// execveat(AT_SYMLINK_NOFOLLOW) tests need /bin/echo to be a regular file.
	for _, name := range []string{"bin/busybox", "bin/echo"} {
		if err := a.copy(name, busybox, 0o755); err != nil {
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
		if err := a.copy(guestPath, r.rootfsFiles[guestPath], 0o755); err != nil {
			return err
		}
	}
	for _, guestPath := range sortedMapKeys(r.auxFiles) {
		if err := a.copy(guestPath, r.auxFiles[guestPath], 0o755); err != nil {
			return err
		}
	}
	for _, target := range r.targets {
		if err := a.copy("bin/"+target, r.targetPath(target), 0o755); err != nil {
			return err
		}
	}
	return nil
}

func sortedMapKeys[V any](m map[string]V) []string {
	keys := make([]string, 0, len(m))
	for k := range m {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return keys
}
