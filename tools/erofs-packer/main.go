// Command erofs-packer builds a deterministic read-only EROFS v1 image from a JSON spec.
package main

import (
	"bytes"
	"cmp"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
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
)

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
	if len(os.Args) != 3 {
		fmt.Fprintf(os.Stderr, "usage: %s <spec.json> <out.erofs>\n", os.Args[0])
		os.Exit(2)
	}
	if err := packFromSpec(os.Args[1], os.Args[2]); err != nil {
		fmt.Fprintf(os.Stderr, "erofs-packer: %v\n", err)
		os.Exit(1)
	}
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
