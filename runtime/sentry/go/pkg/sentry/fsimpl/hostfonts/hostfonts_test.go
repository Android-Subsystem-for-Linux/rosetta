//go:build linux || android

package hostfonts

import (
	"bytes"
	"errors"
	"io"
	"os"
	"path/filepath"
	"testing"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	gvisorerrors "gvisor.dev/gvisor/pkg/errors"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

type fixedClock struct {
	ktime.Clock
}

func (fixedClock) Now() ktime.Time { return ktime.ZeroTime }

func testContext() context.Context {
	return context.WithValue(context.Background(), ktime.CtxRealtimeClock, fixedClock{})
}

type direntCollector struct {
	names []string
}

func (c *direntCollector) Handle(d vfs.Dirent) error {
	c.names = append(c.names, d.Name)
	return nil
}

func setupTestMount(t *testing.T, entries []FontEntry) (*vfs.VirtualFilesystem, *vfs.Mount, *auth.Credentials) {
	t.Helper()
	ctx := testContext()
	vfsObj := &vfs.VirtualFilesystem{}
	if err := vfsObj.Init(ctx); err != nil {
		t.Fatalf("VFS.Init: %v", err)
	}
	vfsObj.MustRegisterFilesystemType(Name, &FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	creds := auth.NewRootCredentials(auth.NewRootUserNamespace())
	mnt, err := vfsObj.MountDisconnected(ctx, creds, "", Name, &vfs.MountOptions{
		ReadOnly: true,
		GetFilesystemOptions: vfs.GetFilesystemOptions{
			InternalMount: true,
			InternalData:  InternalFilesystemOptions{Entries: entries},
		},
	})
	if err != nil {
		t.Fatalf("MountDisconnected: %v", err)
	}
	t.Cleanup(func() { mnt.DecRef(ctx) })
	return vfsObj, mnt, creds
}

func popFor(mnt *vfs.Mount, rel string) *vfs.PathOperation {
	root := vfs.MakeVirtualDentry(mnt, mnt.Root())
	return &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse(rel),
	}
}

func TestHostFontsReadDirStatReadAndReadOnlyGuards(t *testing.T) {
	dir := t.TempDir()
	fontA := filepath.Join(dir, "A.ttf")
	fontB := filepath.Join(dir, "B.otf")
	emptyPath := filepath.Join(dir, "Empty.ttf")
	payloadA := bytes.Repeat([]byte("FONT-A-DATA-"), 512)
	payloadB := []byte("small-font-b")
	if err := os.WriteFile(fontA, payloadA, 0o444); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(fontB, payloadB, 0o444); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(emptyPath, nil, 0o444); err != nil {
		t.Fatal(err)
	}

	const wantMtime = int64(1_700_000_000_123_456_789)
	vfsObj, mnt, creds := setupTestMount(t, []FontEntry{
		{Name: "Zeta.otf", HostPath: fontB, Size: uint64(len(payloadB)), ModTimeNsec: wantMtime},
		{Name: "Alpha.ttf", HostPath: fontA, Size: uint64(len(payloadA)), ModTimeNsec: wantMtime},
		{Name: "Empty.ttf", HostPath: emptyPath, Size: 0},
	})
	ctx := testContext()

	// Root directory stat + deterministic sorted IterDirents.
	rootStat, err := vfsObj.StatAt(ctx, creds, popFor(mnt, "/"), &vfs.StatOptions{})
	if err != nil || rootStat.Mode != linux.ModeDirectory|0o555 {
		t.Fatalf("root stat mode=%#o err=%v, want dir 0555", rootStat.Mode, err)
	}
	dirFD, err := vfsObj.OpenAt(ctx, creds, popFor(mnt, "/"), &vfs.OpenOptions{Flags: linux.O_RDONLY | linux.O_DIRECTORY})
	if err != nil {
		t.Fatalf("open root dir: %v", err)
	}
	var dc direntCollector
	if err := dirFD.IterDirents(ctx, &dc); err != nil {
		t.Fatalf("IterDirents: %v", err)
	}
	dirFD.DecRef(ctx)
	wantNames := []string{".", "..", "Alpha.ttf", "Empty.ttf", "Zeta.otf"}
	if len(dc.names) != len(wantNames) {
		t.Fatalf("dirents = %v, want %v", dc.names, wantNames)
	}
	for i := range wantNames {
		if dc.names[i] != wantNames[i] {
			t.Fatalf("dirents = %v, want %v", dc.names, wantNames)
		}
	}

	// File stat metadata (mode 0444, cached size & mtime).
	st, err := vfsObj.StatAt(ctx, creds, popFor(mnt, "/Alpha.ttf"), &vfs.StatOptions{})
	if err != nil {
		t.Fatalf("stat Alpha.ttf: %v", err)
	}
	if st.Mode != linux.ModeRegular|0o444 || st.Size != uint64(len(payloadA)) || st.Mtime.ToNsec() != wantMtime {
		t.Fatalf("stat Alpha.ttf = %+v, want mode=0444 size=%d mtime=%d", st, len(payloadA), wantMtime)
	}

	// Read-only enforcement on open and mutations.
	for _, flags := range []uint32{linux.O_WRONLY, linux.O_RDWR, linux.O_RDONLY | linux.O_TRUNC} {
		if _, err := vfsObj.OpenAt(ctx, creds, popFor(mnt, "/Alpha.ttf"), &vfs.OpenOptions{Flags: flags}); !linuxerr.Equals(linuxerr.EROFS, err) {
			t.Fatalf("open flags=%#x err=%v, want EROFS", flags, err)
		}
	}
	if err := vfsObj.SetStatAt(ctx, creds, popFor(mnt, "/Alpha.ttf"), &vfs.SetStatOptions{
		Stat: linux.Statx{Mask: linux.STATX_MODE, Mode: 0o644},
	}); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("SetStat err=%v, want EROFS", err)
	}
	if _, err := vfsObj.StatAt(ctx, creds, popFor(mnt, "/Missing.ttf"), &vfs.StatOptions{}); !linuxerr.Equals(linuxerr.ENOENT, err) {
		t.Fatalf("stat missing err=%v, want ENOENT", err)
	}

	// Read, Seek, PRead.
	fd, err := vfsObj.OpenAt(ctx, creds, popFor(mnt, "/Alpha.ttf"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatalf("open Alpha.ttf: %v", err)
	}
	defer fd.DecRef(ctx)

	buf := make([]byte, len(payloadA)+32)
	n, err := fd.Read(ctx, usermem.BytesIOSequence(buf), vfs.ReadOptions{})
	if err != nil || n != int64(len(payloadA)) || !bytes.Equal(buf[:n], payloadA) {
		t.Fatalf("Read n=%d err=%v, want %d bytes matching payload", n, err, len(payloadA))
	}
	pos, err := fd.Seek(ctx, -12, linux.SEEK_END)
	if err != nil || pos != int64(len(payloadA)-12) {
		t.Fatalf("Seek SEEK_END pos=%d err=%v", pos, err)
	}
	tail := make([]byte, 12)
	n, err = fd.Read(ctx, usermem.BytesIOSequence(tail), vfs.ReadOptions{})
	if err != nil || n != 12 || !bytes.Equal(tail, payloadA[len(payloadA)-12:]) {
		t.Fatalf("tail Read n=%d err=%v", n, err)
	}
	preadBuf := make([]byte, 24)
	n, err = fd.PRead(ctx, usermem.BytesIOSequence(preadBuf), 100, vfs.ReadOptions{})
	if err != nil || n != 24 || !bytes.Equal(preadBuf, payloadA[100:124]) {
		t.Fatalf("PRead n=%d err=%v", n, err)
	}
}

func TestHostFontsZeroCopyMMapLifecycleAndEmptyFile(t *testing.T) {
	dir := t.TempDir()
	fontPath := filepath.Join(dir, "TestFont.ttf")
	emptyPath := filepath.Join(dir, "Empty.ttf")
	payload := bytes.Repeat([]byte("0123456789ABCDEF"), 400) // 6400 B (> 1 page)
	if err := os.WriteFile(fontPath, payload, 0o444); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(emptyPath, nil, 0o444); err != nil {
		t.Fatal(err)
	}

	vfsObj, mnt, creds := setupTestMount(t, []FontEntry{
		{Name: "TestFont.ttf", HostPath: fontPath, Size: uint64(len(payload))},
		{Name: "Empty.ttf", HostPath: emptyPath, Size: 0},
	})
	ctx := testContext()

	// Simulate open -> mmap -> close(fd) -> page fault -> munmap -> reopen.
	fd, err := vfsObj.OpenAt(ctx, creds, popFor(mnt, "/TestFont.ttf"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatalf("open TestFont.ttf: %v", err)
	}
	impl := fd.Impl().(*fontFD)
	inode := impl.inode
	backing := impl.backing

	// Shared writable mapping must be rejected.
	badOpts := memmap.MMapOpts{
		Length:   uint64(hostarch.PageSize),
		Offset:   0,
		Perms:    hostarch.ReadWrite,
		MaxPerms: hostarch.ReadWrite,
		Private:  false,
	}
	if err := fd.ConfigureMMap(ctx, &badOpts); !linuxerr.Equals(linuxerr.EROFS, err) {
		t.Fatalf("shared writable ConfigureMMap err=%v, want EROFS", err)
	}

	pgend, _ := hostarch.PageRoundUp(uint64(len(payload)))
	opts := memmap.MMapOpts{
		Length:   pgend,
		Offset:   0,
		Perms:    hostarch.Read,
		MaxPerms: hostarch.Read,
		Private:  true,
	}
	if err := fd.ConfigureMMap(ctx, &opts); err != nil {
		t.Fatalf("ConfigureMMap: %v", err)
	}
	if opts.MappingIdentity == nil || opts.Mappable != backing {
		t.Fatalf("unexpected MMapOpts identity=%v mappable=%v", opts.MappingIdentity, opts.Mappable)
	}

	// Close guest FD while mapping remains active (simulating close(fd) after mmap).
	fd.DecRef(ctx)
	if backing.FD() < 0 {
		t.Fatal("host FD was closed while MappingIdentity is still held")
	}

	// Translate & fault pages through MapInternal.
	req := memmap.MappableRange{Start: 0, End: pgend}
	ts, err := opts.Mappable.Translate(ctx, req, req, hostarch.Read)
	if err != nil || len(ts) != 1 || ts[0].Source != req {
		t.Fatalf("Translate = %+v err=%v", ts, err)
	}
	ts[0].File.IncRef(ts[0].FileRange(), 0)
	bs, err := ts[0].File.MapInternal(ts[0].FileRange(), hostarch.Read)
	if err != nil {
		t.Fatalf("MapInternal: %v", err)
	}
	got := make([]byte, len(payload))
	n, copyErr := safemem.CopySeq(safemem.BlockSeqOf(safemem.BlockFromSafeSlice(got)), bs)
	if copyErr != nil || n != uint64(len(payload)) || !bytes.Equal(got, payload) {
		t.Fatalf("MapInternal CopySeq n=%d err=%v mismatch", n, copyErr)
	}

	// Write fault and past-EOF translate must return BusError.
	if _, err := opts.Mappable.Translate(ctx, req, req, hostarch.Write); err == nil {
		t.Fatal("expected write Translate error")
	}
	beyond := memmap.MappableRange{Start: pgend, End: pgend + uint64(hostarch.PageSize)}
	if _, err := opts.Mappable.Translate(ctx, beyond, beyond, hostarch.Read); err == nil {
		t.Fatal("expected EOF Translate error beyond file size")
	}

	// Unmap and release MappingIdentity -> host FD must close cleanly (zero resident FDs).
	ts[0].File.DecRef(ts[0].FileRange())
	opts.MappingIdentity.DecRef(ctx)
	if backing.FD() != -1 {
		t.Fatalf("host FD = %d after full release, want -1", backing.FD())
	}
	if inode.backing != nil {
		t.Fatal("inode.backing not cleared after release")
	}

	// Reopening creates a fresh backing and reads cleanly.
	fd2, err := vfsObj.OpenAt(ctx, creds, popFor(mnt, "/TestFont.ttf"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatalf("reopen TestFont.ttf: %v", err)
	}
	if fd2.Impl().(*fontFD).backing == backing {
		t.Fatal("reopen reused released hostFontBacking")
	}
	checkBuf := make([]byte, 16)
	if n, err := fd2.Read(ctx, usermem.BytesIOSequence(checkBuf), vfs.ReadOptions{}); err != nil || n != 16 || !bytes.Equal(checkBuf, payload[:16]) {
		t.Fatalf("reopen Read n=%d err=%v", n, err)
	}
	fd2.DecRef(ctx)

	// 0-byte file skips unix.Mmap and reports BusError{EOF}.
	emptyFD, err := vfsObj.OpenAt(ctx, creds, popFor(mnt, "/Empty.ttf"), &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatalf("open Empty.ttf: %v", err)
	}
	defer emptyFD.DecRef(ctx)
	emptyBacking := emptyFD.Impl().(*fontFD).backing
	var busErr *memmap.BusError
	pageSize := uint64(hostarch.PageSize)
	if _, err := emptyBacking.Translate(ctx, memmap.MappableRange{Start: 0, End: pageSize}, memmap.MappableRange{Start: 0, End: pageSize}, hostarch.Read); !errors.As(err, &busErr) || !errors.Is(busErr.Err, io.EOF) {
		t.Fatalf("Translate empty file err=%v, want BusError{io.EOF}", err)
	}
	busErr = nil
	if _, err := emptyBacking.MapInternal(memmap.FileRange{Start: 0, End: pageSize}, hostarch.Read); !errors.As(err, &busErr) || !errors.Is(busErr.Err, io.EOF) {
		t.Fatalf("MapInternal empty file err=%v, want BusError{io.EOF}", err)
	}
}

func TestHostFontsRejectsInvalidEntries(t *testing.T) {
	ctx := testContext()
	vfsObj := &vfs.VirtualFilesystem{}
	if err := vfsObj.Init(ctx); err != nil {
		t.Fatal(err)
	}
	vfsObj.MustRegisterFilesystemType(Name, &FilesystemType{}, &vfs.RegisterFilesystemTypeOptions{})
	creds := auth.NewRootCredentials(auth.NewRootUserNamespace())

	for _, tc := range []struct {
		name    string
		entries []FontEntry
		wantErr *gvisorerrors.Error
	}{
		{name: "empty-name", entries: []FontEntry{{Name: "", HostPath: "/a"}}, wantErr: linuxerr.EINVAL},
		{name: "slash-in-name", entries: []FontEntry{{Name: "a/b.ttf", HostPath: "/a"}}, wantErr: linuxerr.EINVAL},
		{name: "dotdot", entries: []FontEntry{{Name: "..", HostPath: "/a"}}, wantErr: linuxerr.EINVAL},
		{name: "empty-hostpath", entries: []FontEntry{{Name: "a.ttf", HostPath: ""}}, wantErr: linuxerr.EINVAL},
		{name: "duplicate", entries: []FontEntry{{Name: "a.ttf", HostPath: "/a"}, {Name: "a.ttf", HostPath: "/b"}}, wantErr: linuxerr.EEXIST},
	} {
		t.Run(tc.name, func(t *testing.T) {
			_, err := vfsObj.MountDisconnected(ctx, creds, "", Name, &vfs.MountOptions{
				ReadOnly: true,
				GetFilesystemOptions: vfs.GetFilesystemOptions{
					InternalMount: true,
					InternalData:  InternalFilesystemOptions{Entries: tc.entries},
				},
			})
			if !linuxerr.Equals(tc.wantErr, err) {
				t.Fatalf("MountDisconnected err=%v, want %v", err, tc.wantErr)
			}
		})
	}
}
