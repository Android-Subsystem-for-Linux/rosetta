package main

import (
	"bytes"
	"debug/elf"
	"encoding/binary"
	"encoding/json"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"

	erofs "github.com/erofs/go-erofs"
)

func TestPackDeterministicAndLayout(t *testing.T) {
	tmp := t.TempDir()
	treeDir := filepath.Join(tmp, "tree")
	if err := os.MkdirAll(filepath.Join(treeDir, "lib"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(treeDir, "empty-sub"), 0o755); err != nil {
		t.Fatal(err)
	}
	sandboxBacking := filepath.Join(tmp, "execroot-lib.so")
	if err := os.WriteFile(sandboxBacking, []byte("sandboxed-elf"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(sandboxBacking, filepath.Join(treeDir, "lib", "sandbox-file.so")); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("libdemo.so", filepath.Join(treeDir, "lib", "libdemo-tree.so.1")); err != nil {
		t.Fatal(err)
	}
	treeLink := filepath.Join(tmp, "tree-link")
	if err := os.Symlink(treeDir, treeLink); err != nil {
		t.Fatal(err)
	}
	toolPath := filepath.Join(tmp, "tool")
	if err := os.WriteFile(toolPath, []byte("#!/bin/sh\necho hi\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	largeLib := bytes.Repeat([]byte("A"), 20*1024)
	if err := os.WriteFile(filepath.Join(treeDir, "lib", "libdemo.so"), largeLib, 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(treeDir, "README.txt"), []byte("hello"), 0o600); err != nil {
		t.Fatal(err)
	}
	manifestPath := filepath.Join(tmp, "manifest.json")
	if err := os.WriteFile(manifestPath, []byte(`{"executables":["bin/tool"],"symlinks":{"bin/tool-alias":"tool"}}`), 0o600); err != nil {
		t.Fatal(err)
	}

	spec := imageSpec{
		BlockSize: 16384,
		Layers: []layerSpec{
			{
				Prefix:             "opt/demo",
				Files:              [][2]string{{toolPath, "bin/tool"}},
				Trees:              [][2]string{{treeLink, ""}},
				Manifests:          []string{manifestPath},
				ExecutablePrefixes: []string{"lib/"},
				Symlinks:           map[string]string{"lib/libdemo.so.1": "libdemo.so"},
			},
		},
		EmptyDirs: []string{"run/empty"},
	}
	specBytes, err := json.Marshal(spec)
	if err != nil {
		t.Fatal(err)
	}
	specPath := filepath.Join(tmp, "spec.json")
	if err := os.WriteFile(specPath, specBytes, 0o600); err != nil {
		t.Fatal(err)
	}

	out1 := filepath.Join(tmp, "out1.erofs")
	out2 := filepath.Join(tmp, "out2.erofs")
	if err := packFromSpec(specPath, out1); err != nil {
		t.Fatal(err)
	}
	if err := packFromSpec(specPath, out2); err != nil {
		t.Fatal(err)
	}
	raw1, err := os.ReadFile(out1)
	if err != nil {
		t.Fatal(err)
	}
	raw2, err := os.ReadFile(out2)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(raw1, raw2) {
		t.Fatal("non-deterministic EROFS output across repeated runs")
	}

	// Verify superblock magic (0xe0f5e1e2) and 16 KiB block size bits (14).
	if got := binary.LittleEndian.Uint32(raw1[1024:1028]); got != 0xe0f5e1e2 {
		t.Fatalf("superblock magic=%#x, want 0xe0f5e1e2", got)
	}
	if got := raw1[1024+12]; got != 14 {
		t.Fatalf("blksize_bits=%d, want 14 (16 KiB)", got)
	}

	img, err := erofs.Open(bytes.NewReader(raw1))
	if err != nil {
		t.Fatal(err)
	}
	for _, check := range []struct {
		p    string
		mode fs.FileMode
	}{
		{p: ".", mode: fs.ModeDir | 0o555},
		{p: "opt", mode: fs.ModeDir | 0o555},
		{p: "opt/demo", mode: fs.ModeDir | 0o555},
		{p: "opt/demo/bin", mode: fs.ModeDir | 0o555},
		{p: "opt/demo/bin/tool", mode: 0o555},
		{p: "opt/demo/lib/libdemo.so", mode: 0o555},
		{p: "opt/demo/lib/sandbox-file.so", mode: 0o555},
		{p: "opt/demo/README.txt", mode: 0o444},
		{p: "opt/demo/empty-sub", mode: fs.ModeDir | 0o555},
		{p: "run", mode: fs.ModeDir | 0o555},
		{p: "run/empty", mode: fs.ModeDir | 0o555},
	} {
		info, err := fs.Stat(img, check.p)
		if err != nil {
			t.Fatalf("stat %q: %v", check.p, err)
		}
		if got := info.Mode().Type() | info.Mode().Perm(); got != check.mode {
			t.Fatalf("%q mode=%v (%#o), want %v (%#o)", check.p, got, got, check.mode, check.mode)
		}
		if st, ok := info.Sys().(*erofs.Stat); !ok || st.Mode != check.mode {
			t.Fatalf("%q stat=%#v, want mode %v", check.p, info.Sys(), check.mode)
		}
	}
	gotLib, err := fs.ReadFile(img, "opt/demo/lib/libdemo.so")
	if err != nil || !bytes.Equal(gotLib, largeLib) {
		t.Fatalf("read large lib: len=%d err=%v", len(gotLib), err)
	}
	gotSandboxed, err := fs.ReadFile(img, "opt/demo/lib/sandbox-file.so")
	if err != nil || string(gotSandboxed) != "sandboxed-elf" {
		t.Fatalf("read sandbox-file.so: got=%q err=%v", string(gotSandboxed), err)
	}
	entries, err := fs.ReadDir(img, "run/empty")
	if err != nil || len(entries) != 0 {
		t.Fatalf("run/empty entries=%v err=%v, want empty", entries, err)
	}
	rl, ok := img.(interface{ ReadLink(string) (string, error) })
	if !ok {
		t.Fatal("go-erofs fs does not implement ReadLink")
	}
	for link, want := range map[string]string{
		"opt/demo/bin/tool-alias":        "tool",
		"opt/demo/lib/libdemo.so.1":      "libdemo.so",
		"opt/demo/lib/libdemo-tree.so.1": "libdemo.so",
	} {
		got, err := rl.ReadLink(link)
		if err != nil || got != want {
			t.Fatalf("readlink %q=%q err=%v, want %q", link, got, err, want)
		}
	}
}

func TestPackRejectsInvalidInputs(t *testing.T) {
	tmp := t.TempDir()
	f := filepath.Join(tmp, "a")
	if err := os.WriteFile(f, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name string
		spec imageSpec
	}{
		{
			name: "missing-exec",
			spec: imageSpec{
				Layers: []layerSpec{{Files: [][2]string{{f, "a"}}, Executables: []string{"ghost"}}},
			},
		},
		{
			name: "duplicate-file",
			spec: imageSpec{
				Layers: []layerSpec{
					{Files: [][2]string{{f, "a"}}},
					{Files: [][2]string{{f, "a"}}},
				},
			},
		},
		{
			name: "symlink-collision",
			spec: imageSpec{
				Layers: []layerSpec{{Files: [][2]string{{f, "a"}}, Symlinks: map[string]string{"a": "b"}}},
			},
		},
		{
			name: "file-dir-collision",
			spec: imageSpec{
				Layers:    []layerSpec{{Files: [][2]string{{f, "a"}}}},
				EmptyDirs: []string{"a"},
			},
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if _, err := buildPlan(tc.spec); err == nil {
				t.Fatalf("expected error for %s, got nil", tc.name)
			}
		})
	}
}

func TestWrapELFDeterministicAndReadable(t *testing.T) {
	tmp := t.TempDir()
	payloadFile := filepath.Join(tmp, "marker.txt")
	if err := os.WriteFile(payloadFile, []byte("hello-elf-erofs"), 0o600); err != nil {
		t.Fatal(err)
	}
	specPath := filepath.Join(tmp, "spec.json")
	specBytes, err := json.Marshal(imageSpec{
		BlockSize: 16384,
		Layers:    []layerSpec{{Files: [][2]string{{payloadFile, "marker.txt"}}}},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(specPath, specBytes, 0o600); err != nil {
		t.Fatal(err)
	}
	erofsPath := filepath.Join(tmp, "demo.erofs")
	if err := packFromSpec(specPath, erofsPath); err != nil {
		t.Fatal(err)
	}
	rawErofs, err := os.ReadFile(erofsPath)
	if err != nil {
		t.Fatal(err)
	}

	const soname = "libdemo.erofs.sample.so"
	note := elfNoteSpec{
		Name:            "DEMO_EROFS",
		Type:            0x44454d01,
		Version:         1,
		NoteSectionName: ".note.demo.erofs",
		DataSectionName: ".demo.erofs",
	}
	so1 := filepath.Join(tmp, "out1.so")
	so2 := filepath.Join(tmp, "out2.so")
	if err := wrapELF(soname, erofsPath, so1, note); err != nil {
		t.Fatal(err)
	}
	if err := wrapELF(soname, erofsPath, so2, note); err != nil {
		t.Fatal(err)
	}
	wrapped1, err := os.ReadFile(so1)
	if err != nil {
		t.Fatal(err)
	}
	wrapped2, err := os.ReadFile(so2)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(wrapped1, wrapped2) {
		t.Fatal("non-deterministic ELF64 wrapper output across repeated runs")
	}
	if want := 0x4000 + len(rawErofs); len(wrapped1) != want {
		t.Fatalf("wrapped size=%d, want %d (zero trailing bytes)", len(wrapped1), want)
	}
	if !bytes.Equal(wrapped1[0x4000:], rawErofs) {
		t.Fatal("wrapped payload at 0x4000 does not match input EROFS image")
	}

	ef, err := elf.Open(so1)
	if err != nil {
		t.Fatalf("debug/elf.Open failed: %v", err)
	}
	defer func() { _ = ef.Close() }()

	if ef.Class != elf.ELFCLASS64 || ef.Data != elf.ELFDATA2LSB || ef.Type != elf.ET_DYN || ef.Machine != elf.EM_AARCH64 {
		t.Fatalf("unexpected ELF header: class=%v data=%v type=%v machine=%v", ef.Class, ef.Data, ef.Type, ef.Machine)
	}
	if len(ef.Progs) != 5 {
		t.Fatalf("phnum=%d, want 5", len(ef.Progs))
	}
	if len(ef.Sections) != 8 {
		t.Fatalf("shnum=%d, want 8", len(ef.Sections))
	}
	for _, s := range ef.Sections {
		if s.Name == ".demo.erofs" {
			if s.Type != elf.SHT_PROGBITS || s.Flags != elf.SHF_ALLOC || s.Offset != 0x4000 || s.Addr != 0x4000 || s.Addralign != 0x4000 || s.Size != uint64(len(rawErofs)) {
				t.Fatalf("unexpected .demo.erofs section: %+v", s.SectionHeader)
			}
		}
	}

	wantProgTypes := []elf.ProgType{elf.PT_PHDR, elf.PT_LOAD, elf.PT_DYNAMIC, elf.PT_NOTE, elf.PT_GNU_STACK}
	for i, wantType := range wantProgTypes {
		if ef.Progs[i].Type != wantType {
			t.Fatalf("prog[%d].Type=%v, want %v", i, ef.Progs[i].Type, wantType)
		}
	}
	ptPhdr := ef.Progs[0]
	if ptPhdr.Flags != elf.PF_R || ptPhdr.Off != 0x40 || ptPhdr.Vaddr != 0x40 || ptPhdr.Filesz != 280 || ptPhdr.Memsz != 280 || ptPhdr.Align != 8 {
		t.Fatalf("unexpected PT_PHDR: %+v", ptPhdr.ProgHeader)
	}
	ptLoad := ef.Progs[1]
	if ptLoad.Flags != elf.PF_R || ptLoad.Off != 0 || ptLoad.Vaddr != 0 || ptLoad.Filesz != uint64(len(wrapped1)) || ptLoad.Memsz != uint64(len(wrapped1)) || ptLoad.Align != 0x4000 {
		t.Fatalf("unexpected PT_LOAD: %+v", ptLoad.ProgHeader)
	}
	ptNote := ef.Progs[3]
	if ptNote.Flags != elf.PF_R || ptNote.Filesz != 48 || ptNote.Memsz != 48 || ptNote.Align != 4 {
		t.Fatalf("unexpected PT_NOTE header: %+v", ptNote.ProgHeader)
	}
	noteBytes, err := io.ReadAll(ptNote.Open())
	if err != nil {
		t.Fatal(err)
	}
	if got := binary.LittleEndian.Uint32(noteBytes[0:4]); got != 11 {
		t.Fatalf("n_namesz=%d, want 11", got)
	}
	if got := binary.LittleEndian.Uint32(noteBytes[4:8]); got != 24 {
		t.Fatalf("n_descsz=%d, want 24", got)
	}
	if got := binary.LittleEndian.Uint32(noteBytes[8:12]); got != 0x44454d01 {
		t.Fatalf("n_type=%#x, want 0x44454d01", got)
	}
	if got := string(noteBytes[12:23]); got != "DEMO_EROFS\x00" {
		t.Fatalf("note name=%q, want DEMO_EROFS\\x00", got)
	}
	if got := binary.LittleEndian.Uint32(noteBytes[24:28]); got != 1 {
		t.Fatalf("note version=%d, want 1", got)
	}
	if got := binary.LittleEndian.Uint32(noteBytes[28:32]); got != 16384 {
		t.Fatalf("note block_size=%d, want 16384", got)
	}
	if got := binary.LittleEndian.Uint64(noteBytes[32:40]); got != 0x4000 {
		t.Fatalf("note payload_offset=%#x, want 0x4000", got)
	}
	if got := binary.LittleEndian.Uint64(noteBytes[40:48]); got != uint64(len(rawErofs)) {
		t.Fatalf("note payload_size=%d, want %d", got, len(rawErofs))
	}
	ptStack := ef.Progs[4]
	if ptStack.Flags != (elf.PF_R|elf.PF_W) || ptStack.Filesz != 0 || ptStack.Memsz != 0 || ptStack.Align != 16 {
		t.Fatalf("unexpected PT_GNU_STACK: %+v", ptStack.ProgHeader)
	}

	gotSonames, err := ef.DynString(elf.DT_SONAME)
	if err != nil || len(gotSonames) != 1 || gotSonames[0] != soname {
		t.Fatalf("DT_SONAME=%v err=%v, want [%q]", gotSonames, err, soname)
	}
	if needed, err := ef.DynString(elf.DT_NEEDED); err != nil || len(needed) != 0 {
		t.Fatalf("DT_NEEDED=%v err=%v, want empty", needed, err)
	}
	hashSec := ef.Section(".hash")
	if hashSec == nil || hashSec.Type != elf.SHT_HASH || hashSec.Size != 16 {
		t.Fatalf("unexpected .hash section: %v", hashSec)
	}
	hashData, err := hashSec.Data()
	if err != nil {
		t.Fatal(err)
	}
	if got := [4]uint32{
		binary.LittleEndian.Uint32(hashData[0:4]),
		binary.LittleEndian.Uint32(hashData[4:8]),
		binary.LittleEndian.Uint32(hashData[8:12]),
		binary.LittleEndian.Uint32(hashData[12:16]),
	}; got != [4]uint32{1, 1, 0, 0} {
		t.Fatalf(".hash=%v, want [1 1 0 0]", got)
	}

	// Verify all section headers end within [0..0x4000).
	shoff := binary.LittleEndian.Uint64(wrapped1[40:48])
	shentsize := binary.LittleEndian.Uint16(wrapped1[58:60])
	shnum := binary.LittleEndian.Uint16(wrapped1[60:62])
	if end := shoff + uint64(shentsize)*uint64(shnum); end > 0x4000 {
		t.Fatalf("section header end %#x exceeds 0x4000", end)
	}

	// Verify go-erofs reads directly from offset 0x4000.
	soFile, err := os.Open(so1)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = soFile.Close() }()
	img, err := erofs.Open(io.NewSectionReader(soFile, 0x4000, int64(len(rawErofs))))
	if err != nil {
		t.Fatalf("go-erofs failed on wrapped slice: %v", err)
	}
	gotData, err := fs.ReadFile(img, "marker.txt")
	if err != nil || string(gotData) != "hello-elf-erofs" {
		t.Fatalf("marker.txt=%q err=%v, want hello-elf-erofs", string(gotData), err)
	}
}

func TestWrapELFRejectsInvalidInputs(t *testing.T) {
	tmp := t.TempDir()
	valid := make([]byte, 2048)
	binary.LittleEndian.PutUint32(valid[1024:1028], 0xe0f5e1e2)
	valid[1024+12] = 14
	validPath := filepath.Join(tmp, "valid.erofs")
	if err := os.WriteFile(validPath, valid, 0o600); err != nil {
		t.Fatal(err)
	}

	badMagic := append([]byte(nil), valid...)
	binary.LittleEndian.PutUint32(badMagic[1024:1028], 0xdeadbeef)
	badMagicPath := filepath.Join(tmp, "bad-magic.erofs")
	if err := os.WriteFile(badMagicPath, badMagic, 0o600); err != nil {
		t.Fatal(err)
	}

	badBlk := append([]byte(nil), valid...)
	badBlk[1024+12] = 12
	badBlkPath := filepath.Join(tmp, "bad-blk.erofs")
	if err := os.WriteFile(badBlkPath, badBlk, 0o600); err != nil {
		t.Fatal(err)
	}

	truncPath := filepath.Join(tmp, "trunc.erofs")
	if err := os.WriteFile(truncPath, valid[:1039], 0o600); err != nil {
		t.Fatal(err)
	}

	note := elfNoteSpec{
		Name:            "DEMO_EROFS",
		Type:            0x44454d01,
		Version:         1,
		NoteSectionName: ".note.demo.erofs",
		DataSectionName: ".demo.erofs",
	}
	for _, tc := range []struct {
		name   string
		soname string
		inPath string
	}{
		{name: "bad-magic", soname: "libdemo.erofs.bad.so", inPath: badMagicPath},
		{name: "wrong-blocksize", soname: "libdemo.erofs.bad.so", inPath: badBlkPath},
		{name: "truncated", soname: "libdemo.erofs.bad.so", inPath: truncPath},
		{name: "empty-soname", soname: "", inPath: validPath},
		{name: "slash-soname", soname: "a/b.so", inPath: validPath},
		{name: "oversized-soname", soname: strings.Repeat("a", 0x4000) + ".so", inPath: validPath},
	} {
		t.Run(tc.name, func(t *testing.T) {
			outPath := filepath.Join(tmp, tc.name+".so")
			if err := wrapELF(tc.soname, tc.inPath, outPath, note); err == nil {
				t.Fatalf("expected error for %s, got nil", tc.name)
			}
			if _, statErr := os.Stat(outPath); !os.IsNotExist(statErr) {
				t.Fatalf("expected no output file left behind for %s, statErr=%v", tc.name, statErr)
			}
		})
	}
}
