//go:build linux || android

package files

import (
	"errors"
	"os"
	"path/filepath"
	"strconv"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/fsutil"
)

type fixture struct {
	t    *testing.T
	root string
	next uint64
}

func (f *fixture) file(name string) (*os.File, *fsutil.MmapCachedFile) {
	f.t.Helper()
	file, err := os.Create(filepath.Join(f.root, name))
	if err != nil {
		f.t.Fatal(err)
	}
	if _, err = file.WriteString(name); err != nil {
		f.t.Fatal(err)
	}
	f.t.Cleanup(func() { _ = file.Close() })
	source := &fsutil.MmapCachedFile{}
	source.SetFD(int(file.Fd()))
	return file, source
}

func (f *fixture) table(limit int) *Table {
	f.t.Helper()
	seed, source := f.file("seed")
	f.next = 1
	table, err := New(source, int(seed.Fd()), 1, func() uint64 { f.next++; return f.next }, limit)
	if err != nil {
		f.t.Fatal(err)
	}
	f.t.Cleanup(table.Close)
	return table
}

func (f *fixture) confirm(table *Table, update *Update) *os.File {
	f.t.Helper()
	if update == nil {
		return nil
	}
	var received *os.File
	if len(update.Files) != 0 {
		fd, err := unix.FcntlInt(update.Files[0].Fd(), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			f.t.Fatal(err)
		}
		received = os.NewFile(uintptr(fd), "receiver")
		f.t.Cleanup(func() { _ = received.Close() })
	}
	if err := table.Confirm(update, update.Revision); err != nil {
		f.t.Fatal(err)
	}
	update.Close()
	return received
}

func TestFixedFDReadOnlyUpgradeAndStableReuse(t *testing.T) {
	f := fixture{t: t, root: t.TempDir()}
	table := f.table(2)
	rw, _ := f.file("content")
	ro, err := os.Open(rw.Name())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ro.Close() }()
	source := &fsutil.MmapCachedFile{}
	source.SetFD(int(ro.Fd()))
	fd := uint64(ro.Fd())
	update, err := table.Prepare(source, int(fd), false)
	if err != nil {
		t.Fatal(err)
	}
	if update.resource.mode != unix.O_RDONLY {
		t.Fatal("permission was not captured from the duplicate")
	}
	old := f.confirm(table, update)
	table.FinishMapping(4096, 4096, fd, false, true)
	for i := uint64(2); i < 20; i++ {
		stable, err := table.Prepare(source, int(fd), false)
		if err != nil || stable != nil {
			t.Fatalf("stable mapping repeated delivery: %v %+v", err, stable)
		}
		table.FinishMapping(i*4096, 4096, fd, false, true)
	}
	if table.mappings.Len() != 1 {
		t.Fatal("adjacent mappings of one resource were not coalesced")
	}
	if err := unix.Dup3(int(rw.Fd()), int(fd), unix.O_CLOEXEC); err != nil {
		t.Fatal(err)
	}
	update, err = table.Prepare(source, int(fd), true)
	if err != nil {
		t.Fatal(err)
	}
	if update == nil || update.resource.mode != unix.O_RDWR {
		t.Fatal("same-number upgrade was missed")
	}
	fresh := f.confirm(table, update)
	table.FinishMapping(20*4096, 4096, fd, false, true)
	if _, err := unix.Mmap(int(old.Fd()), 0, 4096, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED); !errors.Is(err, unix.EACCES) {
		t.Fatalf("old read-only description was replaced: %v", err)
	}
	memory, err := unix.Mmap(int(fresh.Fd()), 0, 4096, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		t.Fatal(err)
	}
	if err := unix.Munmap(memory); err != nil {
		t.Fatal(err)
	}
	if len(table.resources) != 3 {
		t.Fatal("same inode's different access modes were merged")
	}
}

func TestFDReuseAcrossSourceObjects(t *testing.T) {
	f := fixture{t: t, root: t.TempDir()}
	table := f.table(2)
	old, source := f.file("old")
	fd := int(old.Fd())
	update, err := table.Prepare(source, fd, false)
	if err != nil {
		t.Fatal(err)
	}
	oldID := update.resource.id
	view := f.confirm(table, update)
	table.FinishMapping(4096, 4096, uint64(fd), false, false)
	if err := old.Close(); err != nil {
		t.Fatal(err)
	}
	fresh, _ := f.file("fresh")
	duplicate, err := unix.FcntlInt(fresh.Fd(), unix.F_DUPFD_CLOEXEC, fd+1)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = unix.Close(duplicate) }()
	if int(fresh.Fd()) == fd {
		if err := fresh.Close(); err != nil {
			t.Fatal(err)
		}
	}
	if err := unix.Dup3(duplicate, fd, unix.O_CLOEXEC); err != nil {
		t.Fatal(err)
	}
	reused := os.NewFile(uintptr(fd), "reused")
	defer func() { _ = reused.Close() }()
	newSource := &fsutil.MmapCachedFile{}
	newSource.SetFD(fd)
	update, err = table.Prepare(newSource, fd, false)
	if err != nil {
		t.Fatal(err)
	}
	if update == nil || update.resource.id == oldID {
		t.Fatal("recycled number reused the old identity")
	}
	newView := f.confirm(table, update)
	table.FinishMapping(4096, 4096, uint64(fd), false, true)
	for file, expected := range map[*os.File]string{view: "old", newView: "fresh"} {
		data := make([]byte, len(expected))
		if _, err := file.ReadAt(data, 0); err != nil || string(data) != expected {
			t.Fatalf("wrong description: %q %v", data, err)
		}
	}
}

func TestMappingReplacementFailureAndPartialUnmap(t *testing.T) {
	f := fixture{t: t, root: t.TempDir()}
	table := f.table(2)
	a, sourceA := f.file("a")
	b, sourceB := f.file("b")
	update, err := table.Prepare(sourceA, int(a.Fd()), true)
	if err != nil {
		t.Fatal(err)
	}
	f.confirm(table, update)
	table.FinishMapping(4096, 4*4096, uint64(a.Fd()), false, true)
	ra := table.bindings[uint64(a.Fd())]
	table.Unmap(2*4096, 4096)
	if ra.bytes != 3*4096 || table.mappings.Len() != 2 {
		t.Fatal("partial unmap lost surviving ranges")
	}
	if err := table.BeginMapping(uint64(a.Fd())); err != nil {
		t.Fatal(err)
	}
	table.FinishMapping(2*4096, 4096, uint64(a.Fd()), false, true)
	if ra.bytes != 4*4096 || table.mappings.Len() != 1 {
		t.Fatal("filling a gap did not merge both neighboring references")
	}
	table.Unmap(2*4096, 4096)
	update, err = table.Prepare(sourceB, int(b.Fd()), true)
	if err != nil {
		t.Fatal(err)
	}
	f.confirm(table, update)
	rb := table.bindings[uint64(b.Fd())]
	table.FinishMapping(3*4096, 4096, uint64(b.Fd()), false, false)
	if ra.bytes != 3*4096 || rb.bytes != 0 {
		t.Fatal("failed mapping changed live references")
	}
	update, err = table.Prepare(sourceB, int(b.Fd()), true)
	if err != nil || update != nil || table.NeedsReclaim() {
		t.Fatal("borrowing idle resource triggered retirement")
	}
	table.FinishMapping(3*4096, 4096, uint64(b.Fd()), false, true)
	table.FinishMapping(4096, 4096, 0, true, true)
	if ra.bytes != 4096 || rb.bytes != 4096 {
		t.Fatal("MAP_FIXED or anonymous overwrite was miscounted")
	}
	table.Unmap(0, 6*4096)
	update, err = table.Reclaim(true)
	if err != nil {
		t.Fatal(err)
	}
	f.confirm(table, update)
	if len(table.resources) != 1 || table.mappings.Len() != 0 {
		t.Fatal("Release retained guest resources")
	}
}

func TestActiveResourcesExceedIdleBudgetAndRetireInBatches(t *testing.T) {
	f := fixture{t: t, root: t.TempDir()}
	table := f.table(64)
	for i := 0; i < 70; i++ {
		file, source := f.file(strconv.Itoa(i))
		update, err := table.Prepare(source, int(file.Fd()), true)
		if err != nil {
			t.Fatal(err)
		}
		f.confirm(table, update)
		table.FinishMapping(uint64(i+1)*4096, 4096, uint64(file.Fd()), false, true)
	}
	if len(table.resources) != 71 || table.idle.Len() != 0 || table.NeedsReclaim() {
		t.Fatal("live references were limited by idle budget")
	}
	table.Unmap(4096, 70*4096)
	if table.idle.Len() != 64 {
		t.Fatal("idle cache exceeds budget")
	}
	update, err := table.Reclaim(false)
	if err != nil || len(update.Retired) != 6 {
		t.Fatalf("eviction batch: %+v %v", update, err)
	}
	f.confirm(table, update)
	if len(table.resources) != 65 {
		t.Fatal("retired identity records remained")
	}
}
