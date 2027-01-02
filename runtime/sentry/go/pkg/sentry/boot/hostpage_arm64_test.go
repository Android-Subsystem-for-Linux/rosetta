//go:build (linux || android) && arm64

package boot

import (
	"errors"
	"io"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot/boottest"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/limits"
	"gvisor.dev/gvisor/pkg/sentry/loader"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/mm"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/usage"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func newTestMemoryFile(t *testing.T) *pgalloc.MemoryFile {
	t.Helper()
	f, err := os.CreateTemp(t.TempDir(), "pgalloc-test-*")
	if err != nil {
		t.Fatalf("CreateTemp: %v", err)
	}
	mf, err := pgalloc.NewMemoryFile(f, pgalloc.MemoryFileOpts{
		DisableMemoryAccounting: true,
	})
	if err != nil {
		_ = f.Close()
		t.Fatalf("NewMemoryFile: %v", err)
	}
	t.Cleanup(mf.Destroy)
	return mf
}

func waitForCondition(t *testing.T, timeout time.Duration, desc string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(2 * time.Millisecond)
	}
	t.Fatalf("timed out waiting for %s", desc)
}

func TestHostPagePgallocAlignAndSubreleased16k(t *testing.T) {
	const align16k = 16384

	// Align=16384 must be honored even when HostPageSize == 4096 (protocol region).
	mf4k := newTestMemoryFile(t)
	for _, dir := range []pgalloc.Direction{pgalloc.BottomUp, pgalloc.TopDown} {
		for _, phase := range []uint64{0, 4096, 8192, 12288} {
			fr, err := mf4k.Allocate(4096, pgalloc.AllocOpts{
				Kind:  usage.Anonymous,
				Dir:   dir,
				Align: align16k,
				Phase: phase,
			})
			if err != nil {
				t.Fatalf("Allocate(dir=%v phase=%#x): %v", dir, phase, err)
			}
			if got := fr.Start & (align16k - 1); got != phase {
				t.Fatalf("Allocate(dir=%v phase=%#x) returned %v with phase %#x", dir, phase, fr, got)
			}
			mf4k.DecRef(fr)
		}
	}

	// Simulate a 16 KiB host kernel: verify subreleased16k defers reclamation while a
	// sibling 4K page is live and reclaims the full 16K host page (including FREE
	// sibling gaps) once the last live sibling is released.
	restore := hostarch.SetHostPageShiftForTesting(14)
	defer restore()

	mf16k := newTestMemoryFile(t)
	r0, err := mf16k.Allocate(4096, pgalloc.AllocOpts{Kind: usage.Anonymous, Align: align16k, Phase: 0})
	if err != nil {
		t.Fatalf("Allocate r0: %v", err)
	}
	r1, err := mf16k.Allocate(4096, pgalloc.AllocOpts{Kind: usage.Anonymous, Align: align16k, Phase: 4096})
	if err != nil {
		t.Fatalf("Allocate r1: %v", err)
	}
	if r0.Start != 0 || r1.Start != 4096 {
		t.Fatalf("unexpected initial offsets: r0=%v r1=%v", r0, r1)
	}

	// Drop r0 while r1 is live and [8192, 16384) is a FREE gap.
	mf16k.DecRef(r0)
	waitForCondition(t, 2*time.Second, "r0 recorded in subreleased16k", func() bool {
		return strings.Contains(mf16k.String(), "subreleased16k:")
	})

	// Phase-0 allocation must not reuse [0, 4096) while r1 pins host page 0.
	other, err := mf16k.Allocate(4096, pgalloc.AllocOpts{Kind: usage.Anonymous, Align: align16k, Phase: 0})
	if err != nil {
		t.Fatalf("Allocate other: %v", err)
	}
	if other.Start < align16k {
		t.Fatalf("allocated %v inside pinned host page 0", other)
	}

	// Drop r1: host page 0 now has only subreleased r0, releasing r1, and FREE gaps.
	mf16k.DecRef(r1)
	waitForCondition(t, 2*time.Second, "host page 0 cleared from subreleased16k", func() bool {
		return !strings.Contains(mf16k.String(), "subreleased16k:")
	})

	// Reclaiming the entire 16K host page frees [0, 16384) back to unfreeSmall.
	reclaimed, err := mf16k.Allocate(align16k, pgalloc.AllocOpts{Kind: usage.Anonymous, Align: align16k, Phase: 0})
	if err != nil {
		t.Fatalf("Allocate reclaimed 16K: %v", err)
	}
	if reclaimed.Start != 0 || reclaimed.End != align16k {
		t.Fatalf("reclaimed 16K range = %v, want [0, %#x)", reclaimed, align16k)
	}
	mf16k.DecRef(reclaimed)
	mf16k.DecRef(other)
}

type asEvent struct {
	op    string
	ar    hostarch.AddrRange
	perms hostarch.AccessType
}

type recordingProtectAS struct {
	platform.NoAddressSpaceIO
	mu         sync.Mutex
	events     []asEvent
	mapFileErr error
}

var _ platform.ProtectIfMappedAddressSpace = (*recordingProtectAS)(nil)

func (a *recordingProtectAS) MapFile(addr hostarch.Addr, _ memmap.File, fr memmap.FileRange, at hostarch.AccessType, _ bool) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.events = append(a.events, asEvent{
		op:    "map",
		ar:    hostarch.AddrRange{Start: addr, End: addr + hostarch.Addr(fr.Length())},
		perms: at,
	})
	return a.mapFileErr
}

func (a *recordingProtectAS) Unmap(addr hostarch.Addr, length uint64) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.events = append(a.events, asEvent{
		op: "unmap",
		ar: hostarch.AddrRange{Start: addr, End: addr + hostarch.Addr(length)},
	})
}

func (a *recordingProtectAS) ProtectIfMapped(ar hostarch.AddrRange, at hostarch.AccessType) {
	a.mu.Lock()
	defer a.mu.Unlock()
	a.events = append(a.events, asEvent{op: "protect", ar: ar, perms: at})
}

func (a *recordingProtectAS) Release()  {}
func (a *recordingProtectAS) PreFork()  {}
func (a *recordingProtectAS) PostFork() {}
func (a *recordingProtectAS) PrepareForPtrace(context.Context, platform.MemoryManager) error {
	return nil
}
func (a *recordingProtectAS) UserModifiedGS(context.Context, platform.MemoryManager) error {
	return nil
}

func (a *recordingProtectAS) takeEvents() []asEvent {
	a.mu.Lock()
	defer a.mu.Unlock()
	out := append([]asEvent(nil), a.events...)
	a.events = nil
	return out
}

type recordingPlatform struct {
	boottest.StubPlatform
	mu     sync.Mutex
	spaces []*recordingProtectAS
}

func (p *recordingPlatform) NewAddressSpace(platform.AddressSpaceOptions) (platform.AddressSpace, error) {
	as := &recordingProtectAS{}
	p.mu.Lock()
	p.spaces = append(p.spaces, as)
	p.mu.Unlock()
	return as, nil
}

type mmTestContext struct {
	context.Context
	limits *limits.LimitSet
}

func (c mmTestContext) Value(key any) any {
	if key == limits.CtxLimits {
		return c.limits
	}
	return c.Context.Value(key)
}

func newMMTestContext() context.Context {
	return mmTestContext{
		Context: context.Background(),
		limits:  stackLimitSet(8 << 20),
	}
}

func newTestMM(t *testing.T) (context.Context, *mm.MemoryManager, *recordingProtectAS) {
	t.Helper()
	ctx := newMMTestContext()
	p := &recordingPlatform{}
	mf := newTestMemoryFile(t)
	m, err := mm.NewMemoryManager(p, mf)
	if err != nil {
		t.Fatalf("NewMemoryManager: %v", err)
	}
	if _, err := m.SetMmapLayout(&arch.Context64{}, stackLimitSet(8<<20)); err != nil {
		m.DecUsers(ctx)
		t.Fatalf("SetMmapLayout: %v", err)
	}
	t.Cleanup(func() { m.DecUsers(ctx) })
	return ctx, m, p.spaces[0]
}

func assertEvents(t *testing.T, label string, got, want []asEvent) {
	t.Helper()
	if len(got) != len(want) {
		t.Fatalf("%s: got %d events %+v, want %d %+v", label, len(got), got, len(want), want)
	}
	for i := range want {
		if got[i] != want[i] {
			t.Fatalf("%s[%d]: got %+v, want %+v", label, i, got[i], want[i])
		}
	}
}

func TestHostPageMMProtectAndFork(t *testing.T) {
	ctx, m, as := newTestMM(t)

	addr, err := m.MMap(ctx, memmap.MMapOpts{
		Length:   4096,
		Private:  true,
		Perms:    hostarch.ReadWrite,
		MaxPerms: hostarch.AnyAccess,
	})
	if err != nil {
		t.Fatalf("MMap: %v", err)
	}
	if err := m.HandleUserFault(ctx, addr, hostarch.Write, 0); err != nil {
		t.Fatalf("HandleUserFault: %v", err)
	}
	as.takeEvents()
	ar := hostarch.AddrRange{Start: addr, End: addr + 4096}

	// Pure downgrade RW -> R uses ProtectIfMapped.
	if err := m.MProtect(ctx, addr, 4096, hostarch.Read, false); err != nil {
		t.Fatalf("MProtect RW->R: %v", err)
	}
	assertEvents(t, "RW->R", as.takeEvents(), []asEvent{{op: "protect", ar: ar, perms: hostarch.Read}})

	// Pure upgrade R -> RW is lazy (0 AS IPCs); subsequent write fault maps RW.
	if err := m.MProtect(ctx, addr, 4096, hostarch.ReadWrite, false); err != nil {
		t.Fatalf("MProtect R->RW: %v", err)
	}
	assertEvents(t, "R->RW lazy", as.takeEvents(), nil)
	if err := m.HandleUserFault(ctx, addr, hostarch.Write, 0); err != nil {
		t.Fatalf("HandleUserFault after R->RW: %v", err)
	}
	assertEvents(t, "R->RW demand fault", as.takeEvents(), []asEvent{{op: "map", ar: ar, perms: hostarch.ReadWrite}})

	// Mixed transition RW -> RX (W^X JIT) uses eager MapFile.
	if err := m.MProtect(ctx, addr, 4096, hostarch.AccessType{Read: true, Execute: true}, false); err != nil {
		t.Fatalf("MProtect RW->RX: %v", err)
	}
	assertEvents(t, "RW->RX", as.takeEvents(), []asEvent{{op: "map", ar: ar, perms: hostarch.AccessType{Read: true, Execute: true}}})

	// Pure upgrade RX -> RWX is lazy (0 AS IPCs); pure downgrade RWX -> RX uses ProtectIfMapped.
	if err := m.MProtect(ctx, addr, 4096, hostarch.AnyAccess, false); err != nil {
		t.Fatalf("MProtect RX->RWX: %v", err)
	}
	assertEvents(t, "RX->RWX lazy", as.takeEvents(), nil)
	if err := m.MProtect(ctx, addr, 4096, hostarch.AccessType{Read: true, Execute: true}, false); err != nil {
		t.Fatalf("MProtect RWX->RX: %v", err)
	}
	assertEvents(t, "RWX->RX", as.takeEvents(), []asEvent{{op: "protect", ar: ar, perms: hostarch.AccessType{Read: true, Execute: true}}})

	// Downgrade to PROT_NONE must call Unmap, never ProtectIfMapped.
	if err := m.MProtect(ctx, addr, 4096, hostarch.NoAccess, false); err != nil {
		t.Fatalf("MProtect RX->NONE: %v", err)
	}
	assertEvents(t, "RX->NONE", as.takeEvents(), []asEvent{{op: "unmap", ar: ar}})

	// MapFile failure on mixed transition (RX -> RW) falls back to Unmap so stale perms never remain.
	if err := m.MProtect(ctx, addr, 4096, hostarch.AccessType{Read: true, Execute: true}, false); err != nil {
		t.Fatalf("MProtect NONE->RX: %v", err)
	}
	assertEvents(t, "NONE->RX lazy", as.takeEvents(), nil)
	as.mapFileErr = unix.EIO
	if err := m.MProtect(ctx, addr, 4096, hostarch.ReadWrite, false); err != nil {
		t.Fatalf("MProtect RX->RW (err fallback): %v", err)
	}
	assertEvents(t, "RX->RW fallback", as.takeEvents(), []asEvent{
		{op: "map", ar: ar, perms: hostarch.ReadWrite},
		{op: "unmap", ar: ar},
	})
	as.mapFileErr = nil
}

func TestHostPageMMForkCoalescingAndCOW(t *testing.T) {
	ctx, m, as := newTestMM(t)

	// Three contiguous private pages: RW, RW, RWX.
	base, err := m.MMap(ctx, memmap.MMapOpts{
		Length:   3 * 4096,
		Private:  true,
		Perms:    hostarch.ReadWrite,
		MaxPerms: hostarch.AnyAccess,
	})
	if err != nil {
		t.Fatalf("MMap: %v", err)
	}
	if err := m.MProtect(ctx, base+2*4096, 4096, hostarch.AnyAccess, false); err != nil {
		t.Fatalf("MProtect page 2 RWX: %v", err)
	}
	for i := range 3 {
		if err := m.HandleUserFault(ctx, base+hostarch.Addr(i*4096), hostarch.Write, 0); err != nil {
			t.Fatalf("fault page %d: %v", i, err)
		}
	}
	as.takeEvents()

	child, err := m.Fork(ctx)
	if err != nil {
		t.Fatalf("Fork: %v", err)
	}
	defer child.DecUsers(ctx)

	assertEvents(t, "Fork coalesced ProtectIfMapped", as.takeEvents(), []asEvent{
		{op: "protect", ar: hostarch.AddrRange{Start: base, End: base + 2*4096}, perms: hostarch.Read},
		{op: "protect", ar: hostarch.AddrRange{Start: base + 2*4096, End: base + 3*4096}, perms: hostarch.AccessType{Read: true, Execute: true}},
	})

	// MProtect(RW) on a forked needCOW page must stay read-only (no-op in AS).
	if err := m.MProtect(ctx, base, 4096, hostarch.ReadWrite, false); err != nil {
		t.Fatalf("MProtect post-fork RW: %v", err)
	}
	assertEvents(t, "post-fork MProtect(RW) preserves needCOW", as.takeEvents(), nil)
}

func TestHostPageMMMapStackAndMRemapPhase(t *testing.T) {
	restore := hostarch.SetHostPageShiftForTesting(14)
	defer restore()

	ctx, m, _ := newTestMM(t)

	stackAR, err := m.MapStack(ctx)
	if err != nil {
		t.Fatalf("MapStack: %v", err)
	}
	if !hostarch.IsHostPageAligned(uint64(stackAR.End)) {
		t.Fatalf("MapStack End = %#x, want 16K-aligned", stackAR.End)
	}

	// Anonymous MRemapMayMove preserves non-zero host-page phase (including 2 MiB size).
	const fixedAddr = hostarch.Addr(0x20001000)
	if _, err := m.MMap(ctx, memmap.MMapOpts{
		Length:   4096,
		Addr:     fixedAddr,
		Fixed:    true,
		Private:  true,
		Perms:    hostarch.ReadWrite,
		MaxPerms: hostarch.ReadWrite,
	}); err != nil {
		t.Fatalf("MMap fixed: %v", err)
	}
	// Block in-place growth with an adjacent mapping so MRemapMayMove must relocate.
	if _, err := m.MMap(ctx, memmap.MMapOpts{
		Length:   4096,
		Addr:     fixedAddr + 4096,
		Fixed:    true,
		Private:  true,
		Perms:    hostarch.Read,
		MaxPerms: hostarch.Read,
	}); err != nil {
		t.Fatalf("MMap blocker: %v", err)
	}
	moved8k, err := m.MRemap(ctx, fixedAddr, 4096, 8192, mm.MRemapOpts{Move: mm.MRemapMayMove})
	if err != nil {
		t.Fatalf("MRemap 4K->8K: %v", err)
	}
	if got := hostarch.HostPageOffset(uint64(moved8k)); got != 0x1000 {
		t.Fatalf("MRemap 4K->8K addr = %#x phase %#x, want 0x1000", moved8k, got)
	}
	moved2m, err := m.MRemap(ctx, moved8k, 8192, 2<<20, mm.MRemapOpts{Move: mm.MRemapMayMove})
	if err != nil {
		t.Fatalf("MRemap 8K->2M: %v", err)
	}
	if got := hostarch.HostPageOffset(uint64(moved2m)); got != 0x1000 {
		t.Fatalf("MRemap 8K->2M addr = %#x phase %#x, want 0x1000", moved2m, got)
	}
}

func TestHostPageArchLayoutAndVDSO(t *testing.T) {
	restore := hostarch.SetHostPageShiftForTesting(14)
	defer restore()
	t.Cleanup(func() { arch.ConfigureAddressSpace(1 << 48) })

	var ac arch.Context64
	ls := stackLimitSet(8 << 20)
	for _, tc := range []struct {
		taskSize uintptr
		maxAddr  hostarch.Addr
	}{
		{1 << 39, 312 << 30},
		{1 << 39, 1 << 39},
		{1 << 48, 1 << 48},
	} {
		arch.ConfigureAddressSpace(tc.taskSize)
		for range 32 {
			l, err := ac.NewMmapLayout(0x10000, tc.maxAddr, ls)
			if err != nil {
				t.Fatalf("NewMmapLayout(%#x, %#x): %v", tc.taskSize, tc.maxAddr, err)
			}
			if !hostarch.IsHostPageAligned(uint64(l.BottomUpBase)) || !hostarch.IsHostPageAligned(uint64(l.TopDownBase)) {
				t.Fatalf("layout bases not 16K-aligned: %+v", l)
			}
			pie := ac.PIELoadAddress(l)
			if !hostarch.IsHostPageAligned(uint64(pie)) {
				t.Fatalf("PIELoadAddress = %#x not 16K-aligned", pie)
			}
		}
	}

	mf := newTestMemoryFile(t)
	v, err := loader.PrepareVDSO(mf)
	if err != nil {
		t.Fatalf("PrepareVDSO: %v", err)
	}
	defer v.Release(context.Background())

	paramFR := v.ParamPage.FileRange()
	if !hostarch.IsHostPageAligned(paramFR.Start) {
		t.Fatalf("VDSO ParamPage start = %#x, want 16K-aligned", paramFR.Start)
	}
	if paramFR.Length() != 4096 || v.ParamsFileRange() != paramFR {
		t.Fatalf("VDSO ParamPage = %v ParamsFileRange = %v", paramFR, v.ParamsFileRange())
	}
	// Verify [vvar + vdso] occupy one contiguous 16K-aligned allocation starting at 0.
	next, err := mf.Allocate(4096, pgalloc.AllocOpts{Kind: usage.Anonymous})
	if err != nil {
		t.Fatalf("Allocate after VDSO: %v", err)
	}
	defer mf.DecRef(next)
	if !hostarch.IsHostPageAligned(next.Start) || next.Start <= paramFR.End {
		t.Fatalf("post-VDSO allocation started at %#x (paramFR=%v), expected 16K-aligned unified VDSO region", next.Start, paramFR)
	}
}

func TestDecorFSMMap4KEOF(t *testing.T) {
	assertBusEOF := func(t *testing.T, err error) {
		t.Helper()
		var busErr *memmap.BusError
		if !errors.As(err, &busErr) || !errors.Is(busErr.Err, io.EOF) {
			t.Fatalf("err = %v (%T), want *memmap.BusError{Err: io.EOF}", err, err)
		}
	}

	for _, exclusive := range []bool{true, false} {
		name := "Shared"
		if exclusive {
			name = "Exclusive"
		}
		t.Run(name, func(t *testing.T) {
			hostRoot := t.TempDir()
			if err := os.WriteFile(hostRoot+"/small", make([]byte, 100), 0o644); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(hostRoot+"/empty", nil, 0o644); err != nil {
				t.Fatal(err)
			}
			mountDecorFSProbeOptions(t, hostRoot, false, exclusive, true, "all", "open", nil, func(rt *Runtime) {
				ctx := vfs.WithMountNamespace(rt.Kernel.SupervisorContext(), rt.rootMount)
				fs := rt.Kernel.VFS()
				root := decorFSProbeRoot(t, rt)

				openMappable := func(path string) (*vfs.FileDescription, memmap.Mappable) {
					fd, err := fs.OpenAt(ctx, rt.RootCreds, decorFSProbePath(root, path), &vfs.OpenOptions{Flags: linux.O_RDONLY})
					if err != nil {
						t.Fatal(err)
					}
					opts := memmap.MMapOpts{Length: 16384, Perms: hostarch.Read, MaxPerms: hostarch.Read, Private: true}
					if err := fd.ConfigureMMap(ctx, &opts); err != nil {
						fd.DecRef(ctx)
						t.Fatalf("ConfigureMMap(%s): %v", path, err)
					}
					return fd, opts.Mappable
				}

				emptyFD, emptyMap := openMappable("/empty")
				defer emptyFD.DecRef(ctx)
				if ts, err := emptyMap.Translate(ctx, memmap.MappableRange{Start: 0, End: 4096}, memmap.MappableRange{Start: 0, End: 4096}, hostarch.Read); len(ts) != 0 {
					t.Fatalf("empty file returned translations %+v (err=%v)", ts, err)
				} else {
					assertBusEOF(t, err)
				}

				smallFD, smallMap := openMappable("/small")
				defer smallFD.DecRef(ctx)

				// Within first 4K page succeeds and clamps optional [0, 16K) to [0, 4K).
				ts, err := smallMap.Translate(ctx, memmap.MappableRange{Start: 0, End: 4096}, memmap.MappableRange{Start: 0, End: 16384}, hostarch.Read)
				if err != nil || len(ts) != 1 || ts[0].Source != (memmap.MappableRange{Start: 0, End: 4096}) {
					t.Fatalf("in-range Translate = (%+v, %v), want [0, 4096) nil", ts, err)
				}
				// Page 1 [4K, 8K) past 4K EOF returns BusError{io.EOF}.
				if ts, err := smallMap.Translate(ctx, memmap.MappableRange{Start: 4096, End: 8192}, memmap.MappableRange{Start: 4096, End: 16384}, hostarch.Read); len(ts) != 0 {
					t.Fatalf("past-EOF Translate returned %+v (err=%v)", ts, err)
				} else {
					assertBusEOF(t, err)
				}
				// Straddling [0, 8K) returns partial [0, 4K) + BusError{io.EOF}.
				ts, err = smallMap.Translate(ctx, memmap.MappableRange{Start: 0, End: 8192}, memmap.MappableRange{Start: 0, End: 16384}, hostarch.Read)
				if len(ts) != 1 || ts[0].Source != (memmap.MappableRange{Start: 0, End: 4096}) {
					t.Fatalf("straddling Translate = %+v, want [0, 4096)", ts)
				}
				assertBusEOF(t, err)

				// Shared mount observes external host grow/shrink immediately via fstat.
				if !exclusive {
					if err := os.WriteFile(hostRoot+"/small", make([]byte, 5000), 0o644); err != nil {
						t.Fatal(err)
					}
					ts, err = smallMap.Translate(ctx, memmap.MappableRange{Start: 4096, End: 8192}, memmap.MappableRange{Start: 4096, End: 16384}, hostarch.Read)
					if err != nil || len(ts) != 1 || ts[0].Source != (memmap.MappableRange{Start: 4096, End: 8192}) {
						t.Fatalf("Shared post-grow Translate = (%+v, %v), want [4096, 8192) nil", ts, err)
					}
					if err := os.Truncate(hostRoot+"/small", 100); err != nil {
						t.Fatal(err)
					}
					_, err = smallMap.Translate(ctx, memmap.MappableRange{Start: 4096, End: 8192}, memmap.MappableRange{Start: 4096, End: 16384}, hostarch.Read)
					assertBusEOF(t, err)
				}
			})
		})
	}
}
