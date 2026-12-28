//go:build (linux || android) && arm64

package boot

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot/boottest"
	goerofs "github.com/erofs/go-erofs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/erofs"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/mm"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/usage"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type phaseMapEvent struct {
	addr hostarch.Addr
	file memmap.File
	fr   memmap.FileRange
	at   hostarch.AccessType
}

type phaseRecordingAS struct {
	platform.NoAddressSpaceIO
	mu     sync.Mutex
	events []phaseMapEvent
}

func (a *phaseRecordingAS) MapFile(addr hostarch.Addr, f memmap.File, fr memmap.FileRange, at hostarch.AccessType, _ bool) error {
	a.mu.Lock()
	a.events = append(a.events, phaseMapEvent{addr: addr, file: f, fr: fr, at: at})
	a.mu.Unlock()
	return nil
}

func (a *phaseRecordingAS) Unmap(hostarch.Addr, uint64) {}
func (a *phaseRecordingAS) Release()                    {}
func (a *phaseRecordingAS) PreFork()                    {}
func (a *phaseRecordingAS) PostFork()                   {}
func (a *phaseRecordingAS) PrepareForPtrace(context.Context, platform.MemoryManager) error {
	return nil
}
func (a *phaseRecordingAS) UserModifiedGS(context.Context, platform.MemoryManager) error { return nil }

func (a *phaseRecordingAS) takeEvents() []phaseMapEvent {
	a.mu.Lock()
	defer a.mu.Unlock()
	out := append([]phaseMapEvent(nil), a.events...)
	a.events = nil
	return out
}

type phaseRecordingPlatform struct {
	boottest.StubPlatform
	mu     sync.Mutex
	spaces []*phaseRecordingAS
}

func (p *phaseRecordingPlatform) NewAddressSpace(platform.AddressSpaceOptions) (platform.AddressSpace, error) {
	as := &phaseRecordingAS{}
	p.mu.Lock()
	p.spaces = append(p.spaces, as)
	p.mu.Unlock()
	return as, nil
}

type phaseTestClock struct{}

func (phaseTestClock) Now() ktime.Time                     { return ktime.ZeroTime }
func (phaseTestClock) NewTimer(ktime.Listener) ktime.Timer { return nil }

type phaseTestContext struct {
	mmTestContext
	mf    *pgalloc.MemoryFile
	creds *auth.Credentials
}

func (c phaseTestContext) Value(key any) any {
	switch key {
	case pgalloc.CtxMemoryFile:
		return c.mf
	case ktime.CtxRealtimeClock:
		return phaseTestClock{}
	case auth.CtxCredentials:
		return c.creds
	default:
		return c.mmTestContext.Value(key)
	}
}

func newPhaseTestContext(mf *pgalloc.MemoryFile) phaseTestContext {
	return phaseTestContext{
		mmTestContext: mmTestContext{Context: context.Background(), limits: stackLimitSet(8 << 20)},
		mf:            mf,
		creds:         auth.NewRootCredentials(auth.NewRootUserNamespace()),
	}
}

func newPhaseTestMemoryFile(t *testing.T) *pgalloc.MemoryFile {
	t.Helper()
	f, err := os.CreateTemp(t.TempDir(), "phase-cache-mf-*")
	if err != nil {
		t.Fatalf("CreateTemp: %v", err)
	}
	mf, err := pgalloc.NewMemoryFile(f, pgalloc.MemoryFileOpts{
		DelayedEviction:         pgalloc.DelayedEvictionManual,
		DisableMemoryAccounting: true,
	})
	if err != nil {
		_ = f.Close()
		t.Fatalf("NewMemoryFile: %v", err)
	}
	t.Cleanup(mf.Destroy)
	return mf
}

func newPhaseTestMM(t *testing.T, ctx context.Context, mf *pgalloc.MemoryFile) (*mm.MemoryManager, *phaseRecordingAS) {
	t.Helper()
	p := &phaseRecordingPlatform{}
	m, err := mm.NewMemoryManager(p, mf)
	if err != nil {
		t.Fatalf("NewMemoryManager: %v", err)
	}
	if _, err := m.SetMmapLayout(&arch.Context64{}, stackLimitSet(8<<20)); err != nil {
		m.DecUsers(ctx)
		t.Fatalf("SetMmapLayout: %v", err)
	}
	t.Cleanup(func() { m.DecUsers(ctx) })
	return m, p.spaces[0]
}

func makePatternBytes(pages int) []byte {
	buf := make([]byte, pages*4096)
	for p := range pages {
		base := p * 4096
		for i := range 4096 {
			buf[base+i] = byte((p*37 + i) & 0xff)
		}
	}
	return buf
}

func mountTestEROFSBlob(t *testing.T, ctx context.Context, payload []byte) (*vfs.FileDescription, func()) {
	t.Helper()
	imgBytes := buildTestEROFSBytes(t, func(t *testing.T, w *goerofs.Writer) {
		writeEROFSFile(t, w, "/blob.bin", string(payload), 0o755)
	})
	imgPath := filepath.Join(t.TempDir(), "phase.erofs")
	if err := os.WriteFile(imgPath, imgBytes, 0o644); err != nil {
		t.Fatalf("WriteFile erofs: %v", err)
	}
	imgFD, err := unix.Open(imgPath, unix.O_RDONLY|unix.O_CLOEXEC, 0)
	if err != nil {
		t.Fatalf("Open erofs: %v", err)
	}

	vfsObj := &vfs.VirtualFilesystem{}
	if err := vfsObj.Init(ctx); err != nil {
		_ = unix.Close(imgFD)
		t.Fatalf("VFS.Init: %v", err)
	}
	vfsObj.MustRegisterFilesystemType(erofs.Name, &erofs.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	creds := auth.NewRootCredentials(auth.NewRootUserNamespace())
	mnt, err := vfsObj.MountDisconnected(ctx, creds, "", erofs.Name, &vfs.MountOptions{
		ReadOnly: true,
		GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true,
			Data:          fmt.Sprintf("ifd=%d", imgFD),
		},
	})
	if err != nil {
		_ = unix.Close(imgFD)
		t.Fatalf("MountDisconnected erofs: %v", err)
	}

	root := vfs.MakeVirtualDentry(mnt, mnt.Root())
	fd, err := vfsObj.OpenAt(ctx, creds, &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse("/blob.bin"),
	}, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		mnt.DecRef(ctx)
		t.Fatalf("OpenAt /blob.bin: %v", err)
	}
	return fd, func() {
		fd.DecRef(ctx)
		mnt.DecRef(ctx)
	}
}

func mapFileAt(t *testing.T, ctx context.Context, m *mm.MemoryManager, fd *vfs.FileDescription, addr hostarch.Addr, offset, length uint64, perms, maxPerms hostarch.AccessType) {
	t.Helper()
	opts := memmap.MMapOpts{
		Length:   length,
		Offset:   offset,
		Addr:     addr,
		Fixed:    true,
		Private:  true,
		Perms:    perms,
		MaxPerms: maxPerms,
	}
	if err := fd.ConfigureMMap(ctx, &opts); err != nil {
		t.Fatalf("ConfigureMMap: %v", err)
	}
	if _, err := m.MMap(ctx, opts); err != nil {
		t.Fatalf("MMap(%#x, off=%#x, len=%#x): %v", addr, offset, length, err)
	}
}

func assertMMBytes(t *testing.T, ctx context.Context, m *mm.MemoryManager, addr hostarch.Addr, want []byte) {
	t.Helper()
	got := make([]byte, len(want))
	if _, err := m.CopyIn(ctx, addr, got, usermem.IOOpts{}); err != nil {
		t.Fatalf("CopyIn(%#x, %d): %v", addr, len(want), err)
	}
	if !bytes.Equal(got, want) {
		t.Fatalf("bytes at %#x mismatch (first byte got=%#x want=%#x)", addr, got[0], want[0])
	}
}

func TestPhaseCacheEROFSUniformSharingAndExclusions(t *testing.T) {
	restoreShift := hostarch.SetHostPageShiftForTesting(14)
	t.Cleanup(restoreShift)

	mf := newPhaseTestMemoryFile(t)
	ctx := newPhaseTestContext(mf)
	payload := makePatternBytes(16) // 64 KiB
	fd, cleanup := mountTestEROFSBlob(t, ctx, payload)
	defer cleanup()

	mm1, as1 := newPhaseTestMM(t, ctx, mf)
	mm2, as2 := newPhaseTestMM(t, ctx, mf)

	// 1. Two independent MemoryManagers map misaligned .rodata at different ASLR bases
	// with identical phase (0x3000): both must receive the exact same 16K-aligned mf range.
	const (
		va1 = hostarch.Addr(0x20000000)
		va2 = hostarch.Addr(0x30000000)
	)
	mapFileAt(t, ctx, mm1, fd, va1, 0x1000, 0x8000, hostarch.Read, hostarch.AnyAccess)
	mapFileAt(t, ctx, mm2, fd, va2, 0x1000, 0x8000, hostarch.Read, hostarch.AnyAccess)

	if err := mm1.HandleUserFault(ctx, va1, hostarch.Read, 0); err != nil {
		t.Fatalf("mm1 fault: %v", err)
	}
	if err := mm2.HandleUserFault(ctx, va2, hostarch.Read, 0); err != nil {
		t.Fatalf("mm2 fault: %v", err)
	}
	ev1 := as1.takeEvents()
	ev2 := as2.takeEvents()
	if len(ev1) != 1 || len(ev2) != 1 {
		t.Fatalf("expected 1 MapFile event each, got %d and %d", len(ev1), len(ev2))
	}
	if ev1[0].file != mf || ev1[0].fr.Length() != 16384 || !hostarch.IsHostPageAligned(ev1[0].fr.Start) {
		t.Fatalf("mm1 did not map 16K-aligned phaseCache page: file=%T fr=%v", ev1[0].file, ev1[0].fr)
	}
	if ev2[0].file != mf || ev2[0].fr != ev1[0].fr {
		t.Fatalf("mm2 did not share 1x RAM with mm1: mm1=%v mm2=(%T, %v)", ev1[0].fr, ev2[0].file, ev2[0].fr)
	}
	assertMMBytes(t, ctx, mm1, va1, payload[0x1000:0x5000])
	assertMMBytes(t, ctx, mm2, va2, payload[0x1000:0x5000])

	// 2. Phase-aligned mapping (va % 16K == off % 16K) keeps zero-copy EROFS backing.
	const alignedVA = hostarch.Addr(0x21000000)
	mapFileAt(t, ctx, mm1, fd, alignedVA, 0, 0x4000, hostarch.Read, hostarch.AnyAccess)
	if err := mm1.HandleUserFault(ctx, alignedVA, hostarch.Read, 0); err != nil {
		t.Fatalf("aligned fault: %v", err)
	}
	if ev := as1.takeEvents(); len(ev) != 1 || ev[0].file == mf {
		t.Fatalf("phase-aligned EROFS mapping unexpectedly copied to MemoryFile: %+v", ev)
	}

	// 3. Executable .text misaligned mapping must NEVER be repaired by phaseCache.
	const textVA = hostarch.Addr(0x22000000)
	mapFileAt(t, ctx, mm1, fd, textVA, 0x1000, 0x4000, hostarch.AccessType{Read: true, Execute: true}, hostarch.AnyAccess)
	if err := mm1.HandleUserFault(ctx, textVA, hostarch.Execute, 0); err != nil {
		t.Fatalf("text fault: %v", err)
	}
	if ev := as1.takeEvents(); len(ev) != 1 || ev[0].file == mf {
		t.Fatalf("executable .text mapping unexpectedly routed through phaseCache: %+v", ev)
	}

	// 4. Short-circuit on 4 KiB host kernels (HostPageSize == PageSize).
	t.Run("Host4KShortCircuit", func(t *testing.T) {
		restore4k := hostarch.SetHostPageShiftForTesting(12)
		t.Cleanup(restore4k)
		mf4k := newPhaseTestMemoryFile(t)
		ctx4k := newPhaseTestContext(mf4k)
		fd4k, cleanup4k := mountTestEROFSBlob(t, ctx4k, payload)
		defer cleanup4k()
		mm4k, as4k := newPhaseTestMM(t, ctx4k, mf4k)
		const va4k = hostarch.Addr(0x23000000)
		mapFileAt(t, ctx4k, mm4k, fd4k, va4k, 0x1000, 0x4000, hostarch.Read, hostarch.AnyAccess)
		if err := mm4k.HandleUserFault(ctx4k, va4k, hostarch.Read, 0); err != nil {
			t.Fatalf("4K host fault: %v", err)
		}
		if ev := as4k.takeEvents(); len(ev) != 1 || ev[0].file == mf4k {
			t.Fatalf("4K host unexpectedly routed through phaseCache: %+v", ev)
		}
	})
}

func TestPhaseCacheSealedMemfdAndMutableExclusion(t *testing.T) {
	restoreShift := hostarch.SetHostPageShiftForTesting(14)
	t.Cleanup(restoreShift)

	mf := newPhaseTestMemoryFile(t)
	ctx := newPhaseTestContext(mf)

	vfsObj := &vfs.VirtualFilesystem{}
	if err := vfsObj.Init(ctx); err != nil {
		t.Fatalf("VFS.Init: %v", err)
	}
	vfsObj.MustRegisterFilesystemType(tmpfs.Name, &tmpfs.FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	creds := ctx.creds
	mnt, err := vfsObj.MountDisconnected(ctx, creds, "", tmpfs.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	})
	if err != nil {
		t.Fatalf("MountDisconnected tmpfs: %v", err)
	}
	defer mnt.DecRef(ctx)

	memfd, err := tmpfs.NewMemfd(ctx, creds, mnt, true, "sealed-rodata")
	if err != nil {
		t.Fatalf("NewMemfd: %v", err)
	}
	defer memfd.DecRef(ctx)

	payload := makePatternBytes(8) // 32 KiB
	if _, err := memfd.Write(ctx, usermem.BytesIOSequence(payload), vfs.WriteOptions{}); err != nil {
		t.Fatalf("memfd Write: %v", err)
	}

	mm1, as1 := newPhaseTestMM(t, ctx, mf)
	mm2, as2 := newPhaseTestMM(t, ctx, mf)

	// Unsealed (and write-only sealed without F_SEAL_SHRINK) must NOT be realigned.
	const unsealedVA = hostarch.Addr(0x24001000)
	mapFileAt(t, ctx, mm1, memfd, unsealedVA, 0, 0x8000, hostarch.Read, hostarch.ReadWrite)
	if err := mm1.HandleUserFault(ctx, unsealedVA+0x3000, hostarch.Read, 0); err != nil {
		t.Fatalf("unsealed fault: %v", err)
	}
	if ev := as1.takeEvents(); len(ev) != 1 || hostarch.HostPageOffset(ev[0].fr.Start) == hostarch.HostPageOffset(uint64(ev[0].addr)) {
		t.Fatalf("unsealed memfd was unexpectedly phase-realigned: %+v", ev)
	}
	if err := tmpfs.AddSeals(memfd, linux.F_SEAL_WRITE); err != nil {
		t.Fatalf("AddSeals(F_SEAL_WRITE): %v", err)
	}
	const partialSealVA = hostarch.Addr(0x25001000)
	mapFileAt(t, ctx, mm1, memfd, partialSealVA, 0, 0x8000, hostarch.Read, hostarch.ReadWrite)
	if err := mm1.HandleUserFault(ctx, partialSealVA+0x3000, hostarch.Read, 0); err != nil {
		t.Fatalf("partial-seal fault: %v", err)
	}
	if ev := as1.takeEvents(); len(ev) != 1 || hostarch.HostPageOffset(ev[0].fr.Start) == hostarch.HostPageOffset(uint64(ev[0].addr)) {
		t.Fatalf("F_SEAL_WRITE-only memfd was unexpectedly phase-realigned: %+v", ev)
	}

	// Adding F_SEAL_SHRINK makes memfd immutable: both mm1 and mm2 share one aligned copy.
	if err := tmpfs.AddSeals(memfd, linux.F_SEAL_SHRINK); err != nil {
		t.Fatalf("AddSeals(F_SEAL_SHRINK): %v", err)
	}
	const sealedVA1 = hostarch.Addr(0x26001000)
	const sealedVA2 = hostarch.Addr(0x36001000)
	mapFileAt(t, ctx, mm1, memfd, sealedVA1, 0, 0x8000, hostarch.Read, hostarch.ReadWrite)
	mapFileAt(t, ctx, mm2, memfd, sealedVA2, 0, 0x8000, hostarch.Read, hostarch.ReadWrite)
	// Fault the full 16K host page [0x26004000, 0x26008000) covering file [0x3000, 0x7000).
	if err := mm1.HandleUserFault(ctx, sealedVA1+0x3000, hostarch.Read, 0); err != nil {
		t.Fatalf("sealed mm1 fault: %v", err)
	}
	if err := mm2.HandleUserFault(ctx, sealedVA2+0x3000, hostarch.Read, 0); err != nil {
		t.Fatalf("sealed mm2 fault: %v", err)
	}
	ev1 := as1.takeEvents()
	ev2 := as2.takeEvents()
	if len(ev1) != 1 || len(ev2) != 1 {
		t.Fatalf("expected 1 MapFile each for sealed memfd, got %d and %d", len(ev1), len(ev2))
	}
	if ev1[0].file != mf || ev1[0].fr.Length() != 16384 || !hostarch.IsHostPageAligned(ev1[0].fr.Start) {
		t.Fatalf("sealed memfd not realigned to 16K Uniform: %+v", ev1[0])
	}
	if ev2[0].fr != ev1[0].fr {
		t.Fatalf("sealed memfd not shared across MMs: mm1=%v mm2=%v", ev1[0].fr, ev2[0].fr)
	}
	assertMMBytes(t, ctx, mm1, sealedVA1+0x3000, payload[0x3000:0x7000])
	assertMMBytes(t, ctx, mm2, sealedVA2+0x3000, payload[0x3000:0x7000])
}

func TestPhaseCacheMutableDecorFSExcluded(t *testing.T) {
	restoreShift := hostarch.SetHostPageShiftForTesting(14)
	t.Cleanup(restoreShift)

	payload := makePatternBytes(8) // 32 KiB
	hostRoot := t.TempDir()
	if err := os.WriteFile(filepath.Join(hostRoot, "mut.bin"), payload, 0o644); err != nil {
		t.Fatal(err)
	}
	mountDecorFSProbeOptions(t, hostRoot, false, true, true, "all", "open", nil, func(rt *Runtime) {
		dctx := vfs.WithMountNamespace(rt.Kernel.SupervisorContext(), rt.rootMount)
		root := decorFSProbeRoot(t, rt)
		dfd, err := rt.Kernel.VFS().OpenAt(dctx, rt.RootCreds, decorFSProbePath(root, "/mut.bin"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatal(err)
		}
		defer dfd.DecRef(dctx)
		dm, das := newPhaseTestMM(t, dctx, rt.Kernel.MemoryFile())
		const mutVA = hostarch.Addr(0x27000000)
		mapFileAt(t, dctx, dm, dfd, mutVA, 0x1000, 0x4000, hostarch.Read, hostarch.ReadWrite)
		if err := dm.HandleUserFault(dctx, mutVA, hostarch.Read, 0); err != nil {
			t.Fatalf("decorfs fault: %v", err)
		}
		if ev := das.takeEvents(); len(ev) != 1 || ev[0].file == rt.Kernel.MemoryFile() {
			t.Fatalf("mutable decorfs file unexpectedly copied into phaseCache: %+v", ev)
		}
	})
}

func TestPhaseCacheLRUCapAndEvictionReclaim(t *testing.T) {
	restoreShift := hostarch.SetHostPageShiftForTesting(14)
	t.Cleanup(restoreShift)
	restoreCap := mm.SetPhaseCacheMaxBytesForTesting(32768) // 2 host pages
	t.Cleanup(restoreCap)

	mf := newPhaseTestMemoryFile(t)
	ctx := newPhaseTestContext(mf)
	payload := makePatternBytes(16) // 64 KiB
	fd, cleanup := mountTestEROFSBlob(t, ctx, payload)
	defer cleanup()

	mm1, as1 := newPhaseTestMM(t, ctx, mf)
	mm2, as2 := newPhaseTestMM(t, ctx, mf)

	const base1 = hostarch.Addr(0x20000000)
	const base2 = hostarch.Addr(0x30000000)
	mapFileAt(t, ctx, mm1, fd, base1, 0x1000, 0xc000, hostarch.Read, hostarch.AnyAccess)
	mapFileAt(t, ctx, mm2, fd, base2, 0x1000, 0xc000, hostarch.Read, hostarch.AnyAccess)

	// Populate bucket 0 ([0x20000000, 0x20004000)) and bucket 1 ([0x20004000, 0x20008000)).
	if err := mm1.HandleUserFault(ctx, base1, hostarch.Read, 0); err != nil {
		t.Fatalf("fault bucket 0: %v", err)
	}
	fr0 := as1.takeEvents()[0].fr
	if err := mm1.HandleUserFault(ctx, base1+0x4000, hostarch.Read, 0); err != nil {
		t.Fatalf("fault bucket 1: %v", err)
	}
	// If bucket 1 was allocated contiguously right after bucket 0, mm1 merges
	// both PMAs into one 32K MapFile; bucket 1 is always its trailing 16K page.
	ev1 := as1.takeEvents()[0]
	fr1 := memmap.FileRange{Start: ev1.fr.End - 16384, End: ev1.fr.End}

	// Unmap bucket 0 from mm1 (cache holds sole ref) and touch bucket 1 via mm2 so bucket 0 is LRU tail.
	if err := mm1.MUnmap(ctx, base1, 0x4000); err != nil {
		t.Fatalf("MUnmap bucket 0: %v", err)
	}
	if err := mm2.HandleUserFault(ctx, base2+0x4000, hostarch.Read, 0); err != nil {
		t.Fatalf("mm2 touch bucket 1: %v", err)
	}
	if got := as2.takeEvents()[0].fr; got != fr1 {
		t.Fatalf("mm2 missed cached bucket 1: got %v want %v", got, fr1)
	}

	// Fault bucket 2: exceeds 32 KiB LRU cap -> evicts bucket 0 (LRU tail) and frees fr0.
	if err := mm1.HandleUserFault(ctx, base1+0x8000, hostarch.Read, 0); err != nil {
		t.Fatalf("fault bucket 2: %v", err)
	}
	ev2 := as1.takeEvents()[0]
	fr2 := memmap.FileRange{Start: ev2.fr.End - 16384, End: ev2.fr.End}
	if fr2 == fr0 || fr2 == fr1 {
		t.Fatalf("bucket 2 unexpectedly collided with existing ranges: fr0=%v fr1=%v fr2=%v", fr0, fr1, fr2)
	}
	// Verify fr0 is reclaimed back into mf free space after LRU eviction.
	waitForCondition(t, 2*time.Second, "LRU-evicted bucket 0 reclaimed", func() bool {
		probe, err := mf.Allocate(16384, pgalloc.AllocOpts{Kind: usage.Anonymous, Align: 16384, Phase: 0})
		if err != nil {
			return false
		}
		mf.DecRef(probe)
		return probe == fr0
	})

	// Trigger EvictableMemoryUser.Evict() via MemoryFile.StartEvictions() (SaveTo / pressure path).
	mf.StartEvictions()
	mf.WaitForEvictions()

	// Active mappings in mm1 (bucket 2) remain intact after cache eviction.
	assertMMBytes(t, ctx, mm1, base1+0x8000, payload[0x9000:0xd000])

	// Unmap bucket 1 & 2 from both MMs -> all cached ranges must reclaim cleanly (zero ref leaks).
	if err := mm1.MUnmap(ctx, base1+0x4000, 0x8000); err != nil {
		t.Fatalf("mm1 MUnmap buckets 1..2: %v", err)
	}
	if err := mm2.MUnmap(ctx, base2, 0xc000); err != nil {
		t.Fatalf("mm2 MUnmap: %v", err)
	}
	waitForCondition(t, 2*time.Second, "all evicted phaseCache pages reclaimed", func() bool {
		probe, err := mf.Allocate(3*16384, pgalloc.AllocOpts{Kind: usage.Anonymous, Align: 16384, Phase: 0})
		if err != nil {
			return false
		}
		mf.DecRef(probe)
		return probe.Start <= min(fr0.Start, min(fr1.Start, fr2.Start))
	})

	// Re-map and re-fault bucket 1 after full eviction -> must repopulate cleanly with exact bytes.
	mapFileAt(t, ctx, mm1, fd, base1+0x4000, 0x5000, 0x4000, hostarch.Read, hostarch.AnyAccess)
	if err := mm1.HandleUserFault(ctx, base1+0x4000, hostarch.Read, 0); err != nil {
		t.Fatalf("re-fault bucket 1: %v", err)
	}
	if ev := as1.takeEvents(); len(ev) != 1 || ev[0].file != mf || !hostarch.IsHostPageAligned(ev[0].fr.Start) {
		t.Fatalf("re-fault after eviction failed to repopulate phaseCache: %+v", ev)
	}
	assertMMBytes(t, ctx, mm1, base1+0x4000, payload[0x5000:0x9000])
}
