// Command erofs-packer builds a deterministic read-only EROFS v1 image from a JSON spec.
package main

import (
	"bytes"
	"cmp"
	"debug/elf"
	"encoding/binary"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"io/fs"
	"math"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strings"

	erofs "github.com/erofs/go-erofs"
)

const (
	defaultBlockSize = 16384
	dirMode          = fs.FileMode(0o555)
	fileMode         = fs.FileMode(0o444)
	execMode         = fs.FileMode(0o555)

	erofsSuperblockOff = 1024
	erofsSuperblockEnd = erofsSuperblockOff + 16
	erofsMagic         = uint32(0xe0f5e1e2)
	erofsBlkSizeBits16 = byte(14)

	erofsNoteDescLen = 24
	erofsNoteAlign   = 4
)

type elfNoteSpec struct {
	Name            string
	Type            uint32
	Version         uint32
	NoteSectionName string
	DataSectionName string
}

func (n elfNoteSpec) nameWithNul() string {
	if strings.HasSuffix(n.Name, "\x00") {
		return n.Name
	}
	return n.Name + "\x00"
}

func (n elfNoteSpec) validate() error {
	trimmed := strings.TrimSuffix(n.Name, "\x00")
	if trimmed == "" || strings.ContainsRune(trimmed, 0) {
		return fmt.Errorf("invalid ELF note name %q", n.Name)
	}
	if n.Type == 0 {
		return errors.New("ELF note type must be non-zero")
	}
	if n.Version == 0 {
		return errors.New("ELF note version must be non-zero")
	}
	if n.NoteSectionName == "" || n.DataSectionName == "" {
		return errors.New("ELF note and data section names must be non-empty")
	}
	return nil
}

type imageSpec struct {
	BlockSize int         `json:"block_size"`
	Layers    []layerSpec `json:"layers"`
	EmptyDirs []string    `json:"empty_dirs"`
}

type layerSpec struct {
	Prefix             string            `json:"prefix"`
	Files              [][2]string       `json:"files"`
	Trees              [][2]string       `json:"trees"`
	Manifests          []string          `json:"manifests"`
	Executables        []string          `json:"executables"`
	ExecutablePrefixes []string          `json:"executable_prefixes"`
	Symlinks           map[string]string `json:"symlinks"`
	EmptyDirs          []string          `json:"empty_dirs"`
}

type layerManifest struct {
	Executables []string          `json:"executables"`
	Symlinks    map[string]string `json:"symlinks"`
}

type imagePlan struct {
	blockSize int
	dirs      map[string]struct{}
	files     map[string]string
	execs     map[string]struct{}
	symlinks  map[string]string
}

func main() {
	var err error
	switch {
	case len(os.Args) == 3 && !strings.HasPrefix(os.Args[1], "-"):
		err = packFromSpec(os.Args[1], os.Args[2])
	case len(os.Args) >= 2 && os.Args[1] == "--wrap-elf":
		err = runWrapELF(os.Args[2:])
	default:
		fmt.Fprintf(
			os.Stderr,
			"usage: %s <spec.json> <out.erofs>\n       %s --wrap-elf --note-name <name> --note-type <uint32> [--note-version <n>] [--note-section <sec>] [--data-section <sec>] <soname> <in.erofs> <out.so>\n",
			os.Args[0],
			os.Args[0],
		)
		os.Exit(2)
	}
	if err != nil {
		fmt.Fprintf(os.Stderr, "erofs-packer: %v\n", err)
		os.Exit(1)
	}
}

func runWrapELF(rawArgs []string) error {
	fs := flag.NewFlagSet("wrap-elf", flag.ContinueOnError)
	noteName := fs.String("note-name", "", "PT_NOTE owner name without trailing NUL")
	noteTypeStr := fs.String("note-type", "", "PT_NOTE type (decimal or 0x hex)")
	noteVersion := fs.Uint("note-version", 1, "PT_NOTE descriptor format version")
	noteSection := fs.String("note-section", "", "ELF note section name")
	dataSection := fs.String("data-section", ".erofs", "ELF payload section name")
	if err := fs.Parse(rawArgs); err != nil {
		return err
	}
	if fs.NArg() != 3 {
		return fmt.Errorf("--wrap-elf expects <soname> <in.erofs> <out.so>, got %d arg(s)", fs.NArg())
	}
	if *noteName == "" || *noteTypeStr == "" {
		return errors.New("--wrap-elf requires --note-name and --note-type")
	}
	noteTypeVal, err := strconvParseUint32(*noteTypeStr)
	if err != nil {
		return fmt.Errorf("invalid --note-type %q: %w", *noteTypeStr, err)
	}
	noteSec := *noteSection
	if noteSec == "" {
		noteSec = ".note." + strings.ToLower(strings.ReplaceAll(*noteName, "_", "."))
	}
	if *noteVersion == 0 || uint64(*noteVersion) > math.MaxUint32 {
		return fmt.Errorf("invalid --note-version %d", *noteVersion)
	}
	note := elfNoteSpec{
		Name:            *noteName,
		Type:            noteTypeVal,
		Version:         uint32(*noteVersion),
		NoteSectionName: noteSec,
		DataSectionName: *dataSection,
	}
	return wrapELF(fs.Arg(0), fs.Arg(1), fs.Arg(2), note)
}

func strconvParseUint32(raw string) (uint32, error) {
	var val uint64
	if strings.HasPrefix(raw, "0x") || strings.HasPrefix(raw, "0X") {
		_, err := fmt.Sscanf(raw, "0x%x", &val)
		if err != nil {
			_, err = fmt.Sscanf(raw, "0X%x", &val)
		}
		if err != nil {
			return 0, err
		}
	} else {
		_, err := fmt.Sscanf(raw, "%d", &val)
		if err != nil {
			return 0, err
		}
	}
	if val > math.MaxUint32 {
		return 0, fmt.Errorf("value %d exceeds uint32", val)
	}
	return uint32(val), nil
}

func packFromSpec(specPath, outPath string) error {
	var spec imageSpec
	if err := decodeStrictJSON(specPath, &spec); err != nil {
		return err
	}
	plan, err := buildPlan(spec)
	if err != nil {
		return err
	}
	return writeImage(plan, outPath)
}

func decodeStrictJSON(filePath string, dst any) error {
	raw, err := os.ReadFile(filePath)
	if err != nil {
		return fmt.Errorf("read %q: %w", filePath, err)
	}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.DisallowUnknownFields()
	if err := dec.Decode(dst); err != nil {
		return fmt.Errorf("decode %q: %w", filePath, err)
	}
	var trailing any
	if err := dec.Decode(&trailing); !errors.Is(err, io.EOF) {
		return fmt.Errorf("trailing data in %q", filePath)
	}
	return nil
}

func normalizeRelPath(raw string, allowEmpty bool) (string, error) {
	if strings.ContainsAny(raw, "\\\x00") {
		return "", fmt.Errorf("invalid path %q", raw)
	}
	trimmed := strings.Trim(raw, "/")
	if trimmed == "" {
		if allowEmpty {
			return "", nil
		}
		return "", fmt.Errorf("empty path %q", raw)
	}
	parts := strings.Split(trimmed, "/")
	for _, part := range parts {
		if part == "" || part == "." || part == ".." {
			return "", fmt.Errorf("invalid path component in %q", raw)
		}
	}
	return strings.Join(parts, "/"), nil
}

func joinRel(prefix, rel string) string {
	switch {
	case prefix == "":
		return rel
	case rel == "":
		return prefix
	default:
		return prefix + "/" + rel
	}
}

func buildPlan(spec imageSpec) (*imagePlan, error) {
	blockSize := spec.BlockSize
	if blockSize == 0 {
		blockSize = defaultBlockSize
	}
	if blockSize < 512 || blockSize > 65536 || blockSize&(blockSize-1) != 0 {
		return nil, fmt.Errorf("invalid block_size %d", blockSize)
	}
	p := &imagePlan{
		blockSize: blockSize,
		dirs:      make(map[string]struct{}),
		files:     make(map[string]string),
		execs:     make(map[string]struct{}),
		symlinks:  make(map[string]string),
	}
	for idx, layer := range spec.Layers {
		if err := p.addLayer(layer); err != nil {
			return nil, fmt.Errorf("layer %d (%q): %w", idx, layer.Prefix, err)
		}
	}
	for _, rawDir := range spec.EmptyDirs {
		dir, err := normalizeRelPath(rawDir, false)
		if err != nil {
			return nil, fmt.Errorf("empty_dirs: %w", err)
		}
		p.addDirWithAncestors(dir)
	}
	if err := p.validateCollisions(); err != nil {
		return nil, err
	}
	return p, nil
}

func (p *imagePlan) addLayer(layer layerSpec) error {
	prefix, err := normalizeRelPath(layer.Prefix, true)
	if err != nil {
		return fmt.Errorf("prefix: %w", err)
	}
	layerFiles := make(map[string]struct{})
	addFile := func(src, rawRel string) error {
		rel, err := normalizeRelPath(rawRel, false)
		if err != nil {
			return err
		}
		full := joinRel(prefix, rel)
		if _, dup := p.files[full]; dup {
			return fmt.Errorf("duplicate file %q", full)
		}
		p.files[full] = src
		layerFiles[rel] = struct{}{}
		p.addParentDirs(full)
		return nil
	}

	addDir := func(rawRel string) error {
		rel, err := normalizeRelPath(rawRel, false)
		if err != nil {
			return err
		}
		p.addDirWithAncestors(joinRel(prefix, rel))
		return nil
	}
	addSymlink := func(rawLink, target string) error {
		rel, err := normalizeRelPath(rawLink, false)
		if err != nil {
			return fmt.Errorf("symlink %q: %w", rawLink, err)
		}
		if target == "" || strings.ContainsRune(target, '\x00') {
			return fmt.Errorf("invalid symlink target %q for %q", target, rawLink)
		}
		full := joinRel(prefix, rel)
		if _, dup := p.symlinks[full]; dup {
			return fmt.Errorf("duplicate symlink %q", full)
		}
		p.symlinks[full] = target
		p.addParentDirs(full)
		return nil
	}

	for _, pair := range layer.Files {
		if err := addFile(pair[0], pair[1]); err != nil {
			return err
		}
	}
	for _, pair := range layer.Trees {
		if err := addTree(pair[0], pair[1], addFile, addDir, addSymlink); err != nil {
			return err
		}
	}

	execList := append([]string(nil), layer.Executables...)
	symlinks := make(map[string]string, len(layer.Symlinks))
	for k, v := range layer.Symlinks {
		symlinks[k] = v
	}
	for _, manifestPath := range layer.Manifests {
		var m layerManifest
		if err := decodeStrictJSON(manifestPath, &m); err != nil {
			return err
		}
		execList = append(execList, m.Executables...)
		for k, v := range m.Symlinks {
			if _, dup := symlinks[k]; dup {
				return fmt.Errorf("duplicate symlink %q in manifest %q", k, manifestPath)
			}
			symlinks[k] = v
		}
	}

	seenExec := make(map[string]struct{}, len(execList))
	for _, rawExec := range execList {
		rel, err := normalizeRelPath(rawExec, false)
		if err != nil {
			return fmt.Errorf("executable %q: %w", rawExec, err)
		}
		if _, dup := seenExec[rel]; dup {
			return fmt.Errorf("duplicate executable %q", rel)
		}
		seenExec[rel] = struct{}{}
		if _, ok := layerFiles[rel]; !ok {
			return fmt.Errorf("declared executable does not exist in layer: %q", rel)
		}
		p.execs[joinRel(prefix, rel)] = struct{}{}
	}
	for _, rawPref := range layer.ExecutablePrefixes {
		pref, err := normalizeRelPath(rawPref, false)
		if err != nil {
			return fmt.Errorf("executable_prefixes %q: %w", rawPref, err)
		}
		prefSlash := pref + "/"
		for rel := range layerFiles {
			if rel == pref || strings.HasPrefix(rel, prefSlash) {
				p.execs[joinRel(prefix, rel)] = struct{}{}
			}
		}
	}
	for rawLink, target := range symlinks {
		if err := addSymlink(rawLink, target); err != nil {
			return err
		}
	}
	for _, rawDir := range layer.EmptyDirs {
		if err := addDir(rawDir); err != nil {
			return fmt.Errorf("empty_dirs %q: %w", rawDir, err)
		}
	}
	return nil
}

func addTree(
	srcRoot, rawPrefix string,
	addFile func(src, rel string) error,
	addDir func(rel string) error,
	addSymlink func(link, target string) error,
) error {
	treePrefix, err := normalizeRelPath(rawPrefix, true)
	if err != nil {
		return fmt.Errorf("tree prefix %q: %w", rawPrefix, err)
	}
	resolvedRoot, err := filepath.EvalSymlinks(srcRoot)
	if err != nil {
		return fmt.Errorf("resolve tree %q: %w", srcRoot, err)
	}
	info, err := os.Stat(resolvedRoot)
	if err != nil {
		return fmt.Errorf("stat tree %q: %w", srcRoot, err)
	}
	if !info.IsDir() {
		return addFile(resolvedRoot, joinRel(treePrefix, filepath.Base(srcRoot)))
	}
	return filepath.WalkDir(resolvedRoot, func(full string, d fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if full == resolvedRoot {
			if treePrefix != "" {
				return addDir(treePrefix)
			}
			return nil
		}
		rel, err := filepath.Rel(resolvedRoot, full)
		if err != nil {
			return err
		}
		dest := joinRel(treePrefix, filepath.ToSlash(rel))
		mode := d.Type()
		switch {
		case d.IsDir():
			return addDir(dest)
		case mode.IsRegular():
			return addFile(full, dest)
		case mode&fs.ModeSymlink != 0:
			target, err := os.Readlink(full)
			if err != nil {
				return fmt.Errorf("readlink %q: %w", full, err)
			}
			if !filepath.IsAbs(target) {
				return addSymlink(dest, filepath.ToSlash(target))
			}
			// Bazel local sandboxes materialize regular files inside tree artifacts as absolute
			// symlinks into the execroot. Dereference them as regular files.
			targetInfo, err := os.Stat(full)
			if err != nil {
				return fmt.Errorf("stat symlink %q: %w", full, err)
			}
			if !targetInfo.Mode().IsRegular() {
				return fmt.Errorf("unsupported symlink target type %v at %q (declare guest symlinks in manifest)", targetInfo.Mode().Type(), full)
			}
			return addFile(full, dest)
		default:
			return fmt.Errorf("unsupported file type %v at %q", mode, full)
		}
	})
}

func (p *imagePlan) addParentDirs(rel string) {
	dir := path.Dir(rel)
	if dir == "." || dir == "/" {
		return
	}
	p.addDirWithAncestors(dir)
}

func (p *imagePlan) addDirWithAncestors(dir string) {
	for cur := dir; cur != "." && cur != "/" && cur != ""; cur = path.Dir(cur) {
		p.dirs[cur] = struct{}{}
	}
}

func (p *imagePlan) validateCollisions() error {
	for f := range p.files {
		if _, isDir := p.dirs[f]; isDir {
			return fmt.Errorf("path %q is both a file and a directory", f)
		}
		if _, isLink := p.symlinks[f]; isLink {
			return fmt.Errorf("path %q is both a file and a symlink", f)
		}
	}
	for link := range p.symlinks {
		if _, isDir := p.dirs[link]; isDir {
			return fmt.Errorf("path %q is both a symlink and a directory", link)
		}
	}
	return nil
}

func writeImage(p *imagePlan, outPath string) (retErr error) {
	if err := os.MkdirAll(filepath.Dir(outPath), 0o755); err != nil {
		return err
	}
	outFile, err := os.Create(outPath)
	if err != nil {
		return err
	}
	var w *erofs.Writer
	writerClosed := false
	fileClosed := false
	defer func() {
		if w != nil && !writerClosed {
			_ = w.Close()
		}
		if retErr != nil {
			if !fileClosed {
				_ = outFile.Close()
			}
			_ = os.Remove(outPath)
		}
	}()

	w = erofs.Create(
		outFile,
		erofs.WithBlockSize(p.blockSize),
		erofs.WithBuildTime(0, 0),
		erofs.WithTempDir(filepath.Dir(outPath)),
	)
	if err := w.Mkdir("/", dirMode); err != nil {
		return fmt.Errorf("mkdir root: %w", err)
	}

	dirs := make([]string, 0, len(p.dirs))
	for d := range p.dirs {
		dirs = append(dirs, d)
	}
	slices.SortFunc(dirs, func(a, b string) int {
		if c := cmp.Compare(strings.Count(a, "/"), strings.Count(b, "/")); c != 0 {
			return c
		}
		return cmp.Compare(a, b)
	})
	for _, d := range dirs {
		if err := w.Mkdir("/"+d, dirMode); err != nil {
			return fmt.Errorf("mkdir %q: %w", d, err)
		}
	}

	files := make([]string, 0, len(p.files))
	for f := range p.files {
		files = append(files, f)
	}
	slices.Sort(files)
	for _, rel := range files {
		if err := writeRegularFile(w, rel, p.files[rel], p.execs); err != nil {
			return err
		}
	}

	links := make([]string, 0, len(p.symlinks))
	for l := range p.symlinks {
		links = append(links, l)
	}
	slices.Sort(links)
	for _, rel := range links {
		if err := w.Symlink(p.symlinks[rel], "/"+rel); err != nil {
			return fmt.Errorf("symlink %q -> %q: %w", rel, p.symlinks[rel], err)
		}
	}

	writerClosed = true
	if err := w.Close(); err != nil {
		return fmt.Errorf("finalize erofs: %w", err)
	}
	fileClosed = true
	if err := outFile.Close(); err != nil {
		return fmt.Errorf("close output: %w", err)
	}
	return nil
}

func writeRegularFile(w *erofs.Writer, rel, srcPath string, execs map[string]struct{}) error {
	src, err := os.Open(srcPath)
	if err != nil {
		return fmt.Errorf("open %q for %q: %w", srcPath, rel, err)
	}
	defer func() { _ = src.Close() }()

	dst, err := w.Create("/" + rel)
	if err != nil {
		return fmt.Errorf("create %q: %w", rel, err)
	}
	if _, err := io.Copy(dst, src); err != nil {
		_ = dst.Close()
		return fmt.Errorf("copy %q: %w", rel, err)
	}
	if err := dst.Close(); err != nil {
		return fmt.Errorf("close %q: %w", rel, err)
	}
	mode := fileMode
	if _, isExec := execs[rel]; isExec {
		mode = execMode
	}
	if err := w.Chmod("/"+rel, mode); err != nil {
		return fmt.Errorf("chmod %q: %w", rel, err)
	}
	return nil
}

func alignUp(v, align uint64) uint64 {
	return (v + align - 1) &^ (align - 1)
}

func validateErofsHeader16K(buf []byte) error {
	if len(buf) < erofsSuperblockEnd {
		return fmt.Errorf("truncated EROFS image (%d bytes < %d)", len(buf), erofsSuperblockEnd)
	}
	if magic := binary.LittleEndian.Uint32(buf[erofsSuperblockOff : erofsSuperblockOff+4]); magic != erofsMagic {
		return fmt.Errorf("invalid EROFS magic %#x, want %#x", magic, erofsMagic)
	}
	if bits := buf[erofsSuperblockOff+12]; bits != erofsBlkSizeBits16 {
		return fmt.Errorf("unsupported EROFS blkszbits %d, want %d (16 KiB)", bits, erofsBlkSizeBits16)
	}
	return nil
}

func encodeAt(dst []byte, offset uint64, val any) error {
	var b bytes.Buffer
	if err := binary.Write(&b, binary.LittleEndian, val); err != nil {
		return err
	}
	end := int(offset) + b.Len()
	if end > len(dst) {
		return fmt.Errorf("ELF64 header field at %#x (%d bytes) exceeds %d-byte buffer", offset, b.Len(), len(dst))
	}
	copy(dst[offset:end], b.Bytes())
	return nil
}

func buildErofsELFHeader(soname string, payloadSize uint64, note elfNoteSpec) ([]byte, error) {
	if err := note.validate(); err != nil {
		return nil, err
	}
	if soname == "" || strings.ContainsAny(soname, "/\\\x00") {
		return nil, fmt.Errorf("invalid ELF soname %q", soname)
	}
	if payloadSize < erofsSuperblockEnd {
		return nil, fmt.Errorf("truncated EROFS payload (%d bytes < %d)", payloadSize, erofsSuperblockEnd)
	}
	if payloadSize > math.MaxUint64-defaultBlockSize {
		return nil, fmt.Errorf("EROFS payload size overflow: %d", payloadSize)
	}
	noteName := note.nameWithNul()
	totalSize := uint64(defaultBlockSize) + payloadSize

	dynstr := "\x00" + soname + "\x00"
	shNames := []string{
		"",
		note.NoteSectionName,
		".hash",
		".dynsym",
		".dynstr",
		".dynamic",
		note.DataSectionName,
		".shstrtab",
	}
	var shstrBuf bytes.Buffer
	shNameOff := make([]uint32, len(shNames))
	for i, name := range shNames {
		shNameOff[i] = uint32(shstrBuf.Len())
		shstrBuf.WriteString(name)
		shstrBuf.WriteByte(0)
	}
	shstrtab := shstrBuf.Bytes()

	ehdrSize := uint64(binary.Size(elf.Header64{}))
	phdrSize := uint64(binary.Size(elf.Prog64{}))
	shdrSize := uint64(binary.Size(elf.Section64{}))
	symSize := uint64(binary.Size(elf.Sym64{}))
	dynEntSize := uint64(binary.Size(elf.Dyn64{}))

	const phnum = uint16(5)
	shnum := uint16(len(shNames))

	phdrOff := ehdrSize
	notePaddedNameLen := alignUp(uint64(len(noteName)), erofsNoteAlign)
	noteSize := uint64(12) + notePaddedNameLen + erofsNoteDescLen
	noteOff := alignUp(phdrOff+uint64(phnum)*phdrSize, 8)
	hashSize := uint64(4 * 4)
	hashOff := alignUp(noteOff+noteSize, 4)
	dynsymOff := alignUp(hashOff+hashSize, 8)
	const dynCount = uint64(7)
	dynSize := dynCount * dynEntSize
	dynOff := alignUp(dynsymOff+symSize, 8)
	dynstrOff := dynOff + dynSize
	shstrtabOff := dynstrOff + uint64(len(dynstr))
	shdrOff := alignUp(shstrtabOff+uint64(len(shstrtab)), 8)
	shdrEnd := shdrOff + uint64(shnum)*shdrSize
	if shdrEnd > defaultBlockSize {
		return nil, fmt.Errorf("ELF64 header (%d bytes) exceeds %d-byte page", shdrEnd, defaultBlockSize)
	}

	var ident [elf.EI_NIDENT]byte
	copy(ident[:], elf.ELFMAG)
	ident[elf.EI_CLASS] = byte(elf.ELFCLASS64)
	ident[elf.EI_DATA] = byte(elf.ELFDATA2LSB)
	ident[elf.EI_VERSION] = byte(elf.EV_CURRENT)
	ident[elf.EI_OSABI] = byte(elf.ELFOSABI_NONE)

	ehdr := elf.Header64{
		Ident:     ident,
		Type:      uint16(elf.ET_DYN),
		Machine:   uint16(elf.EM_AARCH64),
		Version:   uint32(elf.EV_CURRENT),
		Phoff:     phdrOff,
		Shoff:     shdrOff,
		Ehsize:    uint16(ehdrSize),
		Phentsize: uint16(phdrSize),
		Phnum:     phnum,
		Shentsize: uint16(shdrSize),
		Shnum:     shnum,
		Shstrndx:  shnum - 1,
	}

	phdrs := []elf.Prog64{
		{
			Type:   uint32(elf.PT_PHDR),
			Flags:  uint32(elf.PF_R),
			Off:    phdrOff,
			Vaddr:  phdrOff,
			Paddr:  phdrOff,
			Filesz: uint64(phnum) * phdrSize,
			Memsz:  uint64(phnum) * phdrSize,
			Align:  8,
		},
		{
			Type:   uint32(elf.PT_LOAD),
			Flags:  uint32(elf.PF_R),
			Off:    0,
			Vaddr:  0,
			Paddr:  0,
			Filesz: totalSize,
			Memsz:  totalSize,
			Align:  defaultBlockSize,
		},
		{
			Type:   uint32(elf.PT_DYNAMIC),
			Flags:  uint32(elf.PF_R),
			Off:    dynOff,
			Vaddr:  dynOff,
			Paddr:  dynOff,
			Filesz: dynSize,
			Memsz:  dynSize,
			Align:  8,
		},
		{
			Type:   uint32(elf.PT_NOTE),
			Flags:  uint32(elf.PF_R),
			Off:    noteOff,
			Vaddr:  noteOff,
			Paddr:  noteOff,
			Filesz: noteSize,
			Memsz:  noteSize,
			Align:  erofsNoteAlign,
		},
		{
			Type:   uint32(elf.PT_GNU_STACK),
			Flags:  uint32(elf.PF_R | elf.PF_W),
			Off:    0,
			Vaddr:  0,
			Paddr:  0,
			Filesz: 0,
			Memsz:  0,
			Align:  16,
		},
	}

	dyns := []elf.Dyn64{
		{Tag: int64(elf.DT_SONAME), Val: 1},
		{Tag: int64(elf.DT_HASH), Val: hashOff},
		{Tag: int64(elf.DT_STRTAB), Val: dynstrOff},
		{Tag: int64(elf.DT_SYMTAB), Val: dynsymOff},
		{Tag: int64(elf.DT_STRSZ), Val: uint64(len(dynstr))},
		{Tag: int64(elf.DT_SYMENT), Val: symSize},
		{Tag: int64(elf.DT_NULL), Val: 0},
	}

	// Single empty bucket/chain satisfies Bionic soinfo::prelink_image without div-by-zero.
	sysvHash := [4]uint32{1, 1, 0, 0}

	shdrs := []elf.Section64{
		{},
		{
			Name:      shNameOff[1],
			Type:      uint32(elf.SHT_NOTE),
			Flags:     uint64(elf.SHF_ALLOC),
			Addr:      noteOff,
			Off:       noteOff,
			Size:      noteSize,
			Addralign: erofsNoteAlign,
		},
		{
			Name:      shNameOff[2],
			Type:      uint32(elf.SHT_HASH),
			Flags:     uint64(elf.SHF_ALLOC),
			Addr:      hashOff,
			Off:       hashOff,
			Size:      hashSize,
			Link:      3,
			Addralign: 4,
			Entsize:   4,
		},
		{
			Name:      shNameOff[3],
			Type:      uint32(elf.SHT_DYNSYM),
			Flags:     uint64(elf.SHF_ALLOC),
			Addr:      dynsymOff,
			Off:       dynsymOff,
			Size:      symSize,
			Link:      4,
			Info:      1,
			Addralign: 8,
			Entsize:   symSize,
		},
		{
			Name:      shNameOff[4],
			Type:      uint32(elf.SHT_STRTAB),
			Flags:     uint64(elf.SHF_ALLOC),
			Addr:      dynstrOff,
			Off:       dynstrOff,
			Size:      uint64(len(dynstr)),
			Addralign: 1,
		},
		{
			Name:      shNameOff[5],
			Type:      uint32(elf.SHT_DYNAMIC),
			Flags:     uint64(elf.SHF_ALLOC),
			Addr:      dynOff,
			Off:       dynOff,
			Size:      dynSize,
			Link:      4,
			Addralign: 8,
			Entsize:   dynEntSize,
		},
		{
			Name:      shNameOff[6],
			Type:      uint32(elf.SHT_PROGBITS),
			Flags:     uint64(elf.SHF_ALLOC),
			Addr:      defaultBlockSize,
			Off:       defaultBlockSize,
			Size:      payloadSize,
			Addralign: defaultBlockSize,
		},
		{
			Name:      shNameOff[7],
			Type:      uint32(elf.SHT_STRTAB),
			Off:       shstrtabOff,
			Size:      uint64(len(shstrtab)),
			Addralign: 1,
		},
	}

	hdr := make([]byte, defaultBlockSize)
	if err := encodeAt(hdr, 0, ehdr); err != nil {
		return nil, err
	}
	if err := encodeAt(hdr, phdrOff, phdrs); err != nil {
		return nil, err
	}
	descOff := noteOff + 12 + notePaddedNameLen
	binary.LittleEndian.PutUint32(hdr[noteOff:noteOff+4], uint32(len(noteName)))
	binary.LittleEndian.PutUint32(hdr[noteOff+4:noteOff+8], erofsNoteDescLen)
	binary.LittleEndian.PutUint32(hdr[noteOff+8:noteOff+12], note.Type)
	copy(hdr[noteOff+12:], noteName)
	binary.LittleEndian.PutUint32(hdr[descOff:descOff+4], note.Version)
	binary.LittleEndian.PutUint32(hdr[descOff+4:descOff+8], defaultBlockSize)
	binary.LittleEndian.PutUint64(hdr[descOff+8:descOff+16], defaultBlockSize)
	binary.LittleEndian.PutUint64(hdr[descOff+16:descOff+24], payloadSize)

	if err := encodeAt(hdr, hashOff, sysvHash); err != nil {
		return nil, err
	}
	if err := encodeAt(hdr, dynsymOff, elf.Sym64{}); err != nil {
		return nil, err
	}
	if err := encodeAt(hdr, dynOff, dyns); err != nil {
		return nil, err
	}
	copy(hdr[dynstrOff:], dynstr)
	copy(hdr[shstrtabOff:], shstrtab)
	if err := encodeAt(hdr, shdrOff, shdrs); err != nil {
		return nil, err
	}
	return hdr, nil
}

func wrapELF(soname, inPath, outPath string, note elfNoteSpec) (retErr error) {
	inFile, err := os.Open(inPath)
	if err != nil {
		return fmt.Errorf("open %q: %w", inPath, err)
	}
	defer func() { _ = inFile.Close() }()

	info, err := inFile.Stat()
	if err != nil {
		return fmt.Errorf("stat %q: %w", inPath, err)
	}
	if !info.Mode().IsRegular() {
		return fmt.Errorf("input %q must be a regular file", inPath)
	}
	if info.Size() < erofsSuperblockEnd {
		return fmt.Errorf("input %q is truncated (%d bytes < %d)", inPath, info.Size(), erofsSuperblockEnd)
	}

	var prefix [erofsSuperblockEnd]byte
	if _, err := io.ReadFull(inFile, prefix[:]); err != nil {
		return fmt.Errorf("read header from %q: %w", inPath, err)
	}
	if err := validateErofsHeader16K(prefix[:]); err != nil {
		return fmt.Errorf("validate %q: %w", inPath, err)
	}

	hdr, err := buildErofsELFHeader(soname, uint64(info.Size()), note)
	if err != nil {
		return err
	}

	if err := os.MkdirAll(filepath.Dir(outPath), 0o755); err != nil {
		return err
	}
	outFile, err := os.Create(outPath)
	if err != nil {
		return err
	}
	fileClosed := false
	defer func() {
		if retErr != nil {
			if !fileClosed {
				_ = outFile.Close()
			}
			_ = os.Remove(outPath)
		}
	}()

	if _, err := outFile.Write(hdr); err != nil {
		return fmt.Errorf("write ELF header to %q: %w", outPath, err)
	}
	if _, err := outFile.Write(prefix[:]); err != nil {
		return fmt.Errorf("write EROFS header to %q: %w", outPath, err)
	}
	copied, err := io.Copy(outFile, inFile)
	if err != nil {
		return fmt.Errorf("copy EROFS payload from %q to %q: %w", inPath, outPath, err)
	}
	if int64(len(prefix))+copied != info.Size() {
		return fmt.Errorf("input %q size changed during wrap (copied %d, want %d)", inPath, int64(len(prefix))+copied, info.Size())
	}

	fileClosed = true
	if err := outFile.Close(); err != nil {
		return fmt.Errorf("close output %q: %w", outPath, err)
	}
	return nil
}
