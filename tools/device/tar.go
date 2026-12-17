package main

import (
	"archive/tar"
	"bytes"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

var upstreamEtc = map[string]string{
	"passwd":        "root:x:0:0:root:/root:/bin/sh\nnobody:x:65534:65534:nobody:/nonexistent:/bin/false\n",
	"group":         "root:x:0:\nnogroup:x:65534:\n",
	"hosts":         "127.0.0.1 localhost\n::1 localhost\n",
	"nsswitch.conf": "passwd: files\ngroup: files\nhosts: files dns\n",
}

// tarBuilder writes deterministic tar archives owned by (uid, gid).
type tarBuilder struct {
	w        *tar.Writer
	uid, gid int
	created  map[string]bool
}

func writeTar(w io.Writer, uid, gid int, build func(*tarBuilder) error) error {
	b := &tarBuilder{w: tar.NewWriter(w), uid: uid, gid: gid, created: map[string]bool{}}
	err := build(b)
	if closeErr := b.w.Close(); err == nil {
		err = closeErr
	}
	return err
}

func writeTarFile(archivePath string, uid, gid int, build func(*tarBuilder) error) error {
	file, err := os.Create(archivePath)
	if err != nil {
		return err
	}
	err = writeTar(file, uid, gid, build)
	if closeErr := file.Close(); err == nil {
		err = closeErr
	}
	return err
}

func buildTarBytes(uid, gid int, build func(*tarBuilder) error) ([]byte, error) {
	var buf bytes.Buffer
	if err := writeTar(&buf, uid, gid, build); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

func resolveGlibcAndBusybox() (libcPath, busyboxPath string, err error) {
	if libcPath, err = resolveRunfile(rlocGuestLibc); err != nil {
		return "", "", fmt.Errorf("resolve guest glibc runfile: %w", err)
	}
	if busyboxPath, err = resolveRunfile(rlocBusybox); err != nil {
		return "", "", fmt.Errorf("resolve busybox runfile: %w", err)
	}
	return libcPath, busyboxPath, nil
}

func (b *tarBuilder) entry(h *tar.Header) error {
	h.Uid, h.Gid, h.Uname, h.Gname, h.ModTime = b.uid, b.gid, "", "", time.Unix(0, 0)
	return b.w.WriteHeader(h)
}

func (b *tarBuilder) directories(names ...string) error {
	for _, name := range names {
		if b.created[name] {
			continue
		}
		if err := b.entry(&tar.Header{Typeflag: tar.TypeDir, Name: name + "/", Mode: 0o755}); err != nil {
			return err
		}
		b.created[name] = true
	}
	return nil
}

func (b *tarBuilder) bytes(name string, data []byte, mode int64) error {
	if err := b.entry(&tar.Header{Typeflag: tar.TypeReg, Name: name, Mode: mode, Size: int64(len(data))}); err != nil {
		return err
	}
	_, err := b.w.Write(data)
	return err
}

func (b *tarBuilder) streamFile(srcPath string) error {
	src, err := os.Open(srcPath)
	if err != nil {
		return err
	}
	defer func() { _ = src.Close() }()
	_, err = io.Copy(b.w, src)
	return err
}

func (b *tarBuilder) copyFileInfo(name, srcPath string, info fs.FileInfo, mode int64) error {
	if mode == 0 {
		mode = int64(info.Mode().Perm())
	}
	if err := b.entry(&tar.Header{Typeflag: tar.TypeReg, Name: name, Mode: mode, Size: info.Size()}); err != nil {
		return err
	}
	return b.streamFile(srcPath)
}

// copyFile streams srcPath into the archive as name with mode 0o755.
func (b *tarBuilder) copyFile(name, srcPath string) error {
	info, err := os.Stat(srcPath)
	if err != nil {
		return err
	}
	return b.copyFileInfo(name, srcPath, info, 0o755)
}

func (b *tarBuilder) symlink(name, target string) error {
	return b.entry(&tar.Header{Typeflag: tar.TypeSymlink, Name: name, Linkname: target, Mode: 0o777})
}

func (b *tarBuilder) addEtc() error {
	for _, name := range sortedMapKeys(upstreamEtc) {
		if err := b.bytes("etc/"+name, []byte(upstreamEtc[name]), 0o644); err != nil {
			return err
		}
	}
	return nil
}

// addGlibcAndBusybox populates a minimal Linux ARM64 guest rootfs with /etc, glibc shared
// libraries (plus /lib/aarch64-linux-gnu symlinks), and BusyBox with applet symlinks.
func (b *tarBuilder) addGlibcAndBusybox(extraDirs, applets []string) error {
	libcPath, busyboxPath, err := resolveGlibcAndBusybox()
	if err != nil {
		return err
	}
	baseDirs := []string{"bin", "etc", "lib", "lib/aarch64-linux-gnu", "lib64", "proc", "sys", "dev", "tmp", "mnt"}
	if err := b.directories(append(baseDirs, extraDirs...)...); err != nil {
		return err
	}
	if err := b.addEtc(); err != nil {
		return err
	}
	libDir := filepath.Dir(libcPath)
	entries, err := os.ReadDir(libDir)
	if err != nil {
		return fmt.Errorf("read guest glibc dir %s: %w", libDir, err)
	}
	for _, e := range entries {
		if e.IsDir() || !strings.Contains(e.Name(), ".so") {
			continue
		}
		if err := b.copyFile("lib/"+e.Name(), filepath.Join(libDir, e.Name())); err != nil {
			return err
		}
		if err := b.symlink("lib/aarch64-linux-gnu/"+e.Name(), "../"+e.Name()); err != nil {
			return err
		}
	}
	if err := b.copyFile("bin/busybox", busyboxPath); err != nil {
		return err
	}
	for _, applet := range applets {
		if err := b.symlink("bin/"+applet, "busybox"); err != nil {
			return err
		}
	}
	return nil
}

func (b *tarBuilder) addMappedFiles(prefix string, files map[string]string) error {
	for _, rel := range sortedMapKeys(files) {
		info, err := os.Stat(files[rel])
		if err != nil {
			return err
		}
		if !info.Mode().IsRegular() {
			continue
		}
		if err := b.copyFileInfo(prefix+"/"+filepath.ToSlash(rel), files[rel], info, 0); err != nil {
			return err
		}
	}
	return nil
}

func (b *tarBuilder) addTree(root string) error {
	return filepath.WalkDir(root, func(p string, entry fs.DirEntry, err error) error {
		if err != nil || p == root {
			return err
		}
		info, err := entry.Info()
		if err != nil {
			return err
		}
		link := ""
		if info.Mode()&fs.ModeSymlink != 0 {
			if link, err = os.Readlink(p); err != nil {
				return err
			}
		}
		header, err := tar.FileInfoHeader(info, link)
		if err != nil {
			return err
		}
		rel, err := filepath.Rel(root, p)
		if err != nil {
			return err
		}
		header.Name = filepath.ToSlash(rel)
		if entry.IsDir() {
			header.Name += "/"
		}
		header.Uid, header.Gid, header.Uname, header.Gname = b.uid, b.gid, "", ""
		if err := b.w.WriteHeader(header); err != nil {
			return err
		}
		if !info.Mode().IsRegular() {
			return nil
		}
		return b.streamFile(p)
	})
}

func (b *tarBuilder) addTarRegFiles(tarPath, prefix string) error {
	f, err := os.Open(tarPath)
	if err != nil {
		return fmt.Errorf("open data tar %s: %w", tarPath, err)
	}
	defer func() { _ = f.Close() }()
	tr := tar.NewReader(f)
	for {
		hdr, err := tr.Next()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return fmt.Errorf("read data tar %s: %w", tarPath, err)
		}
		name := strings.TrimPrefix(path.Clean(hdr.Name), "/")
		if name == "" || name == "." || strings.HasPrefix(name, "..") || hdr.Typeflag != tar.TypeReg {
			continue
		}
		dst := prefix + "/" + name
		var missing []string
		for dir := path.Dir(dst); dir != "." && dir != "/" && !b.created[dir]; dir = path.Dir(dir) {
			missing = append(missing, dir)
		}
		slices.Reverse(missing)
		if err := b.directories(missing...); err != nil {
			return err
		}
		if err := b.entry(&tar.Header{Name: dst, Mode: 0o644, Size: hdr.Size, Typeflag: tar.TypeReg}); err != nil {
			return err
		}
		if _, err := io.Copy(b.w, tr); err != nil {
			return fmt.Errorf("stream entry %s from %s: %w", hdr.Name, tarPath, err)
		}
	}
}
