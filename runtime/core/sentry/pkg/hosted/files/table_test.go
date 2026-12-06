//go:build linux || android

package files

import (
	"errors"
	"hash/maphash"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strconv"
	"testing"
	"time"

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
	if update, err := table.Reclaim(true); err != nil || update != nil {
		t.Fatalf("flush without pending retirement: %+v %v", update, err)
	}
	if len(table.resources) != 3 || table.mappings.Len() != 0 || table.idle.Len() != 2 {
		t.Fatal("released stub did not keep its idle references")
	}
	// 复用该空闲 stub 的下一个 guest 直接借用已交付的引用。
	if update, err := table.Prepare(sourceA, int(a.Fd()), false); err != nil || update != nil {
		t.Fatalf("reused stub delivered its idle reference again: %+v %v", update, err)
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
	if update, err := table.Reclaim(false); err != nil || update != nil {
		t.Fatalf("small batch was not deferred: %+v %v", update, err)
	}
	table.retiredSince = time.Now().Add(-ReclaimInterval)
	update, err := table.Reclaim(false)
	if err != nil || len(update.Retired) != 6 {
		t.Fatalf("eviction batch: %+v %v", update, err)
	}
	f.confirm(table, update)
	if len(table.resources) != 65 {
		t.Fatal("retired identity records remained")
	}
}

func TestAdaptiveIdleCycleAndPressure(t *testing.T) {
	for _, limit := range []int{64, 512} {
		t.Run(strconv.Itoa(limit), func(t *testing.T) {
			f := fixture{t: t, root: t.TempDir()}
			table := f.table(limit)
			fds := make([]*os.File, 128)
			sources := make([]*fsutil.MmapCachedFile, 128)
			for i := range fds {
				fds[i], sources[i] = f.file(strconv.Itoa(i))
			}
			hits, imports, standalone := 0, 0, 0
			for i := 0; i < 128*32; i++ {
				fd := uint64(fds[i%128].Fd())
				update, err := table.Prepare(sources[i%128], int(fd), false)
				if err != nil {
					t.Fatal(err)
				}
				if update != nil {
					imports++
					if err := table.Confirm(update, update.Revision); err != nil {
						t.Fatal(err)
					}
					update.Close()
				} else if i >= 128*8 {
					hits++
				}
				table.FinishMapping(4096, 4096, fd, false, true)
				table.Unmap(4096, 4096)
				if table.idle.Len() > table.controller.actual.capacity {
					t.Fatal("resident exceeds budget")
				}
				if table.NeedsReclaim() {
					u, err := table.Reclaim(false)
					if err != nil {
						t.Fatal(err)
					}
					if u != nil {
						standalone++
						f.confirm(table, u)
					}
				}
			}
			percent := float64(hits) * 100 / (128 * 24)
			minimum := 45.0
			if limit == 512 {
				minimum = 95
			}
			if percent < minimum {
				t.Fatalf("idle cycle hit %.2f%% < %.2f%%", percent, minimum)
			}
			if standalone > 2 {
				t.Fatalf("per-eviction RPC returned: %d for %d imports", standalone, imports)
			}
			t.Logf("limit=%d hit=%.2f%% imports=%d standalone=%d budget=%d LIRS=%v", limit, percent, imports, standalone, table.controller.actual.capacity, table.controller.actual.lirs)
			// Native pressure also consumes the reserved slots; all idle resources
			// must become retirement candidates, with no active mapping affected.
			table.SetHeadroom(100, 100+uint64(table.idle.Len()), 64)
			if table.idle.Len() != 0 || table.controller.hard != 0 {
				t.Fatal("FD pressure did not drain idle resources")
			}
			u, err := table.Reclaim(false)
			if err != nil || u == nil {
				t.Fatalf("pressure retirement: %v", err)
			}
			f.confirm(table, u)
			if len(table.resources) != 1 {
				t.Fatal("pressure left unowned resources")
			}
		})
	}
}

func TestRetirementPiggybackPreservesReplacement(t *testing.T) {
	f := fixture{t: t, root: t.TempDir()}
	table := f.table(1)
	rw, source := f.file("upgrade")
	ro, err := os.Open(rw.Name())
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = ro.Close() }()
	fd := int(ro.Fd())
	u, err := table.Prepare(source, fd, false)
	if err != nil {
		t.Fatal(err)
	}
	oldID := u.resource.id
	f.confirm(table, u)
	table.FinishMapping(4096, 4096, uint64(fd), false, false)
	if err := unix.Dup3(int(rw.Fd()), fd, unix.O_CLOEXEC); err != nil {
		t.Fatal(err)
	}
	u, err = table.Prepare(source, fd, true)
	if err != nil {
		t.Fatal(err)
	}
	if len(u.Retired) != 1 || u.Retired[0] != oldID || len(u.Removed) != 0 {
		t.Fatalf("replacement and retirement conflict: %+v", u)
	}
	f.confirm(table, u)
	if table.bindings[uint64(fd)] == nil || table.resources[oldID] != nil {
		t.Fatal("replacement binding was lost")
	}
	table.FinishMapping(4096, 4096, uint64(fd), false, true)
	table.SetHeadroom(1, 1, 64)
	if table.bindings[uint64(fd)].bytes != 4096 || len(table.retired) != 0 {
		t.Fatal("pressure retired a live mapping")
	}
}

func TestShadowPoliciesAndBoundedSampling(t *testing.T) {
	seed := maphash.MakeSeed()
	for _, tc := range []struct {
		limit, working int
		minimum        float64
	}{
		{64, 65, 94}, {64, 128, 45}, {64, 512, 10}, {8192, 2048, 90},
	} {
		c := newController(tc.limit)
		actual := make(map[uint64]bool)
		hits := 0
		for i := 0; i < tc.working*40; i++ {
			key := maphash.Comparable(seed, i%tc.working)
			if i >= tc.working*20 && actual[key] {
				hits++
			}
			switched := c.access(key)
			if switched {
				for key := range actual {
					if !c.actual.contains(key) {
						delete(actual, key)
					}
				}
			} else {
				for _, changed := range c.actual.changed {
					if !c.actual.contains(changed) {
						delete(actual, changed)
					}
				}
			}
			if c.actual.contains(key) {
				actual[key] = true
			}
			if len(actual) > c.actual.capacity {
				t.Fatal("policy exceeds budget")
			}
		}
		percent := float64(hits) * 100 / float64(tc.working*20)
		if percent < tc.minimum {
			t.Fatalf("limit=%d working=%d hit=%.2f%% budget=%d LIRS=%v", tc.limit, tc.working, percent, c.actual.capacity, c.actual.lirs)
		}
		for _, model := range c.models {
			if model.policy.residents > 256 || len(model.policy.entries) > 2*model.policy.capacity {
				t.Fatal("shadow metadata is unbounded")
			}
		}
	}
	// All-zero evidence cannot justify shrinking a working set beyond history.
	c := newController(64)
	for i := 0; i < 16384; i++ {
		c.access(uint64(i))
	}
	if c.actual.capacity != 64 {
		t.Fatal("scan was used as false evidence for shrinking")
	}
	c.setLimit(0)
	if c.actual.capacity != 0 {
		t.Fatal("hard resource pressure ignored")
	}
	c.setLimit(128)
	if c.actual.capacity > 128 {
		t.Fatal("resource recovery exceeded ceiling")
	}
	c = newController(100)
	for i, model := range c.models {
		if model.capacity == 100 && !model.policy.lirs {
			c.switchTo(i)
			break
		}
	}
	for i := 0; i < 400; i++ {
		c.access(uint64(i % 80))
	}
	before := c.actual
	c.setLimit(101)
	if c.actual != before {
		t.Fatal("FD snapshot fluctuation discarded a valid retention policy")
	}
	c.setLimit(0)
	c.setLimit(100)
	if c.actual.capacity != 64 {
		t.Fatal("pressure recovery did not resume the initial budget")
	}
}

func BenchmarkAdaptiveMetadata(b *testing.B) {
	for _, working := range []int{128, 2048} {
		b.Run(strconv.Itoa(working), func(b *testing.B) {
			seed := maphash.MakeSeed()
			keys := make([]uint64, working)
			for i := range keys {
				keys[i] = maphash.Comparable(seed, i)
			}
			c := newController(32768)
			for i := 0; i < 4*working; i++ {
				c.access(keys[i%working])
			}
			b.ReportAllocs()
			b.ResetTimer()
			for i := 0; i < b.N; i++ {
				c.access(keys[i%working])
			}
		})
	}
}

// The request names are test labels only; decisions receive anonymous keys.
func TestAdaptiveWorkloadTransitions(t *testing.T) {
	seed := maphash.MakeSeed()
	c := newController(64)
	resident := make(map[uint64]bool)
	rng := rand.New(rand.NewPCG(20261017, 64))
	type workload struct {
		name       string
		references []int
		minimum    float64
	}
	cases := []workload{}
	loop := make([]int, 16384)
	hotScan := make([]int, 16384)
	burst := make([]int, 16384)
	moving := make([]int, 16384)
	uniform := make([]int, 16384)
	for i := range loop {
		loop[i] = i % 128
		if i%256 < 192 {
			hotScan[i] = i % 16
		} else {
			hotScan[i] = 1000 + i
		}
		burst[i] = 100000 + i/4
		moving[i] = 200000 + (i/2048)*32 + i%32
		uniform[i] = rng.IntN(1024)
	}
	cases = append(cases, workload{"loop", loop, 45},
		workload{"hot-and-scan", hotScan, 70},
		workload{"recency-bursts", burst, 70},
		workload{"moving-hot", moving, 95},
		workload{"uniform", uniform, 4})
	for _, tc := range cases {
		hits := 0
		for i, input := range tc.references {
			key := maphash.Comparable(seed, input)
			if i >= 4096 && resident[key] {
				hits++
			}
			switched := c.access(key)
			if switched {
				for key := range resident {
					if !c.actual.contains(key) {
						delete(resident, key)
					}
				}
			} else {
				for _, key := range c.actual.changed {
					if !c.actual.contains(key) {
						delete(resident, key)
					}
				}
			}
			if c.actual.contains(key) {
				resident[key] = true
			}
		}
		percent := float64(hits) * 100 / float64(len(tc.references)-4096)
		t.Logf("phase=%s hit=%.2f%% budget=%d LIRS=%v", tc.name, percent, c.actual.capacity, c.actual.lirs)
		if percent < tc.minimum {
			t.Fatalf("phase %s did not adapt", tc.name)
		}
		for _, model := range c.models {
			p := model.policy
			if len(p.entries)+len(p.free) > 2*p.capacity+1 {
				t.Fatal("pooled metadata exceeded bound")
			}
			for _, l := range []*policyList{&p.stack, &p.queue, &p.ghosts} {
				count := 0
				var previous *policyEntry
				for e := l.first; e != nil; e = e.next[l.kind] {
					count++
					if count > len(p.entries) || e.previous[l.kind] != previous || !e.linked[l.kind] || p.entries[e.key] != e {
						t.Fatal("invalid policy list")
					}
					previous = e
				}
				if count != l.count || previous != l.last {
					t.Fatal("invalid policy list endpoints")
				}
			}
		}
	}
}

func TestPressureReductionImmediatelyFlushesSmallRetirement(t *testing.T) {
	f := fixture{t: t, root: t.TempDir()}
	table := f.table(64)
	for i := 0; i < 64; i++ {
		file, source := f.file(strconv.Itoa(i))
		update, err := table.Prepare(source, int(file.Fd()), true)
		if err != nil {
			t.Fatal(err)
		}
		if err := table.Confirm(update, update.Revision); err != nil {
			t.Fatal(err)
		}
		update.Close()
		table.FinishMapping(uint64(i+1)*4096, 4096, uint64(file.Fd()), false, true)
	}
	table.Unmap(4096, 64*4096)
	if table.NeedsReclaim() {
		t.Fatal("pressure-free cache unexpectedly needs retirement")
	}
	table.SetHeadroom(128, 65, 64)
	if table.idle.Len() != 63 || len(table.retired) != 1 || !table.NeedsReclaim() {
		t.Fatal("pressure reduction did not force the small pending batch")
	}
	update, err := table.Reclaim(false)
	if err != nil || update == nil || len(update.Retired) != 1 {
		t.Fatalf("pressure batch: %+v %v", update, err)
	}
	f.confirm(table, update)
	if table.NeedsReclaim() || table.pressureReclaim {
		t.Fatal("pressure flush was not acknowledged")
	}
}

type noIdleCacheFile struct {
	fsutil.MmapCachedFile
}

func (*noIdleCacheFile) NoIdleCache() bool { return true }

func TestNoIdleCacheRetiresImmediatelyOnUnmap(t *testing.T) {
	f := fixture{t: t, root: t.TempDir()}
	table := f.table(64)
	file, _ := f.file("dmabuf")
	source := &noIdleCacheFile{}
	source.SetFD(int(file.Fd()))

	update, err := table.Prepare(source, int(file.Fd()), true)
	if err != nil {
		t.Fatal(err)
	}
	f.confirm(table, update)
	table.FinishMapping(4096, 4096, uint64(file.Fd()), false, true)

	table.Unmap(4096, 4096)
	if table.idle.Len() != 0 {
		t.Fatalf("NoIdleCache file entered idle LRU (len=%d)", table.idle.Len())
	}
	if len(table.retired) != 1 || !table.NeedsReclaim() {
		t.Fatalf("NoIdleCache file did not retire immediately (retired=%d, needsReclaim=%v)", len(table.retired), table.NeedsReclaim())
	}
	reclaim, err := table.Reclaim(false)
	if err != nil || reclaim == nil || len(reclaim.Retired) != 1 {
		t.Fatalf("Reclaim(false) = %+v, %v; want 1 retired", reclaim, err)
	}
	f.confirm(table, reclaim)
	if table.NeedsReclaim() {
		t.Fatal("reclaim state not cleared after Confirm")
	}
}
