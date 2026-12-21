package layer

import (
	"archive/tar"
	"bytes"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"golang.org/x/sys/unix"
)

type fdSamplingReader struct {
	r          io.Reader
	dir        string
	sampleStep int
	readBytes  int
	nextSample int
	peak       int
	sampleErr  error
}

func (f *fdSamplingReader) Read(p []byte) (int, error) {
	n, err := f.r.Read(p)
	f.readBytes += n
	if f.readBytes >= f.nextSample {
		f.nextSample = f.readBytes + f.sampleStep
		if count, countErr := openFDsUnder(f.dir); countErr != nil {
			f.sampleErr = countErr
		} else if count > f.peak {
			f.peak = count
		}
	}
	return n, err
}

func openFDsUnder(dir string) (int, error) {
	cleanDir := filepath.Clean(dir)
	prefix := cleanDir + string(filepath.Separator)
	entries, err := os.ReadDir("/proc/self/fd")
	if err != nil {
		return 0, err
	}
	count := 0
	for _, entry := range entries {
		target, err := os.Readlink(filepath.Join("/proc/self/fd", entry.Name()))
		if err != nil {
			continue
		}
		if target == cleanDir || strings.HasPrefix(target, prefix) {
			count++
		}
	}
	return count, nil
}

func TestApplyBoundsOpenDirectoryFDs(t *testing.T) {
	host, dataDir := openTestHost(t)
	layerDir := makeLayerDirs(t, dataDir, "many-dirs")[0]

	const numDirs = 600
	t.Cleanup(func() {
		for i := 0; i < numDirs; i += 2 {
			_ = os.Chmod(filepath.Join(layerDir, fmt.Sprintf("d%03d", i)), 0o755)
		}
	})
	entries := make([]tarEntry, 0, numDirs*2+10)
	for i := range numDirs {
		dirName := fmt.Sprintf("d%03d", i)
		mode := int64(0o755)
		if i%2 == 0 {
			mode = 0o555
		}
		entries = append(entries,
			tarEntry{tar.Header{Name: dirName + "/", Typeflag: tar.TypeDir, Mode: mode}, ""},
			tarEntry{tar.Header{Name: dirName + "/f.txt", Typeflag: tar.TypeReg, Mode: 0o644}, fmt.Sprintf("payload-%03d", i)},
		)
	}
	// Cross-subtree hardlink back to an evicted read-only directory.
	entries = append(entries, tarEntry{
		hdr: tar.Header{Name: fmt.Sprintf("d%03d/hardlink.txt", numDirs-1), Typeflag: tar.TypeLink, Linkname: "d000/f.txt"},
	})
	rawTar := buildTar(t, entries)

	sampler := &fdSamplingReader{
		r:          bytes.NewReader(rawTar),
		dir:        layerDir,
		sampleStep: 4096,
	}
	if err := Apply(host, layerDir, sampler); err != nil {
		t.Fatalf("Apply: %v", err)
	}
	if sampler.sampleErr != nil {
		t.Fatalf("openFDsUnder during Apply: %v", sampler.sampleErr)
	}

	if sampler.peak == 0 {
		t.Fatal("expected to observe open layer FDs during Apply")
	}
	if sampler.peak > maxCachedDirs+4 {
		t.Fatalf("open layer FDs peaked at %d, want <= %d (numDirs=%d)", sampler.peak, maxCachedDirs+4, numDirs)
	}
	after, err := openFDsUnder(layerDir)
	if err != nil {
		t.Fatalf("openFDsUnder after: %v", err)
	}
	if after != 0 {
		t.Fatalf("layer FDs leaked after Apply: %d still open", after)
	}

	v, err := OpenView(host, []string{layerDir}, false, nil)
	if err != nil {
		t.Fatalf("OpenView: %v", err)
	}
	defer v.Close()

	d0, err := v.StatRaw("/d000", false)
	if err != nil {
		t.Fatalf("StatRaw /d000: %v", err)
	}
	if d0.Stat.Mode&0o7777 != 0o555 {
		t.Fatalf("/d000 mode = %#o, want 0555", d0.Stat.Mode&0o7777)
	}
	orig, err := v.StatRaw("/d000/f.txt", false)
	if err != nil {
		t.Fatalf("StatRaw /d000/f.txt: %v", err)
	}
	linkPath := fmt.Sprintf("/d%03d/hardlink.txt", numDirs-1)
	link, err := v.StatRaw(linkPath, false)
	if err != nil {
		t.Fatalf("StatRaw %s: %v", linkPath, err)
	}
	if orig.Stat.Ino != link.Stat.Ino || orig.Stat.Nlink != 2 || link.Stat.Mode&unix.S_IFMT != unix.S_IFREG {
		t.Fatalf("hardlink mismatch: orig=(ino=%d nlink=%d) link=(ino=%d mode=%#o)", orig.Stat.Ino, orig.Stat.Nlink, link.Stat.Ino, link.Stat.Mode)
	}
	got, err := v.ReadFile(linkPath)
	if err != nil || string(got) != "payload-000" {
		t.Fatalf("ReadFile %s = %q, err=%v", linkPath, got, err)
	}
}
