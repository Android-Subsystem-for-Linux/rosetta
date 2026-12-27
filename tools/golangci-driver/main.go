// Command golangci-driver runs gofmt and pinned golangci-lint inside a hermetic
// Bazel test sandbox using rules_go GoPkgInfo as a GOPACKAGESDRIVER (zero `go list`).
package main

import (
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"go/build"
	"go/parser"
	"go/token"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

type manifest struct {
	GolangciBin string            `json:"golangci_bin"`
	GofmtBin    string            `json:"gofmt_bin"`
	GoBinDir    string            `json:"go_bin_dir"`
	ConfigPath  string            `json:"config_path"`
	Goos        string            `json:"goos"`
	Goarch      string            `json:"goarch"`
	BuildTags   []string          `json:"build_tags"`
	StdlibJSON  string            `json:"stdlib_json"`
	PkgJSONs    []string          `json:"pkg_jsons"`
	RootIDs     []string          `json:"root_ids"`
	FormatFiles []string          `json:"format_files"`
	PathMap     map[string]string `json:"path_map"`
}

type flatPackage struct {
	ID              string            `json:"ID"`
	Name            string            `json:"Name,omitempty"`
	PkgPath         string            `json:"PkgPath,omitempty"`
	Standard        bool              `json:"Standard,omitempty"`
	GoFiles         []string          `json:"GoFiles,omitempty"`
	CompiledGoFiles []string          `json:"CompiledGoFiles,omitempty"`
	OtherFiles      []string          `json:"OtherFiles,omitempty"`
	ExportFile      string            `json:"ExportFile,omitempty"`
	Imports         map[string]string `json:"Imports,omitempty"`
}

type driverResponse struct {
	NotHandled bool           `json:"NotHandled"`
	Compiler   string         `json:"Compiler"`
	Arch       string         `json:"Arch"`
	Roots      []string       `json:"Roots"`
	Packages   []*flatPackage `json:"Packages"`
}

func main() {
	manifestFlag := flag.String("run-manifest", "", "run gofmt + golangci-lint using this JSON manifest")
	flag.Parse()

	if *manifestFlag != "" {
		if err := runLint(*manifestFlag); err != nil {
			fmt.Fprintln(os.Stderr, "golangci-driver:", err)
			os.Exit(1)
		}
		return
	}

	// Otherwise invoked by golangci-lint / go/packages as GOPACKAGESDRIVER.
	mPath := os.Getenv("GOLANGCI_DRIVER_MANIFEST")
	if mPath == "" {
		fmt.Fprintln(os.Stderr, "golangci-driver: GOLANGCI_DRIVER_MANIFEST not set")
		os.Exit(1)
	}
	if err := serveDriver(mPath); err != nil {
		fmt.Fprintln(os.Stderr, "golangci-driver:", err)
		os.Exit(1)
	}
}

func runfilesRoot() (string, error) {
	cwd, err := os.Getwd()
	if err != nil {
		return "", err
	}
	return filepath.Abs(cwd)
}

func resolveRunfile(root, shortPath string) string {
	if filepath.IsAbs(shortPath) {
		return shortPath
	}
	// External repo short_paths start with "../<repo>/...".
	return filepath.Clean(filepath.Join(root, shortPath))
}

func runLint(manifestPath string) error {
	root, err := runfilesRoot()
	if err != nil {
		return err
	}
	raw, err := os.ReadFile(manifestPath)
	if err != nil {
		return fmt.Errorf("read manifest %s: %w", manifestPath, err)
	}
	var m manifest
	if err := json.Unmarshal(raw, &m); err != nil {
		return fmt.Errorf("parse manifest: %w", err)
	}

	// 1. Check gofmt on handwritten Go sources.
	if len(m.FormatFiles) > 0 {
		gofmt := resolveRunfile(root, m.GofmtBin)
		args := []string{"-l"}
		for _, f := range m.FormatFiles {
			args = append(args, resolveRunfile(root, f))
		}
		out, err := exec.Command(gofmt, args...).CombinedOutput()
		if err != nil {
			return fmt.Errorf("gofmt failed: %w\n%s", err, out)
		}
		if len(bytes.TrimSpace(out)) > 0 {
			return fmt.Errorf("gofmt unformatted files:\n%s", out)
		}
	}

	// 2. Run pinned golangci-lint with self as GOPACKAGESDRIVER.
	selfExe, err := os.Executable()
	if err != nil {
		return err
	}
	absManifest, err := filepath.Abs(manifestPath)
	if err != nil {
		return err
	}
	tmpDir, err := os.MkdirTemp("", "golangci-driver-*")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(tmpDir) }()

	golangciBin := resolveRunfile(root, m.GolangciBin)
	configPath := resolveRunfile(root, m.ConfigPath)
	goBinDir := resolveRunfile(root, m.GoBinDir)

	args := []string{
		"run",
		"--config", configPath,
		"--allow-parallel-runners",
	}
	if len(m.BuildTags) > 0 {
		args = append(args, "--build-tags", strings.Join(m.BuildTags, ","))
	}
	patterns, err := targetPatterns(m.RootIDs)
	if err != nil {
		return err
	}
	args = append(args, patterns...)

	cmd := exec.Command(golangciBin, args...)
	cmd.Dir = root
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	pathValue := goBinDir
	if inherited := os.Getenv("PATH"); inherited != "" {
		pathValue += string(os.PathListSeparator) + inherited
	}
	cmd.Env = []string{
		"PATH=" + pathValue,
		"HOME=" + tmpDir,
		"XDG_CACHE_HOME=" + filepath.Join(tmpDir, "cache"),
		"GOLANGCI_LINT_CACHE=" + filepath.Join(tmpDir, "golangci-cache"),
		"GOCACHE=" + filepath.Join(tmpDir, "gocache"),
		"GOPATH=" + filepath.Join(tmpDir, "gopath"),
		"GOOS=" + m.Goos,
		"GOARCH=" + m.Goarch,
		"CGO_ENABLED=1",
		"GOPACKAGESDRIVER=" + selfExe,
		"GOLANGCI_DRIVER_MANIFEST=" + absManifest,
		"GOLANGCI_DRIVER_RUNFILES_ROOT=" + root,
		"GOLANGCI_DRIVER_CGO_REWRITE_DIR=" + filepath.Join(tmpDir, "cgo-rewrite"),
	}
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("golangci-lint failed: %w", err)
	}
	return nil
}

func serveDriver(manifestPath string) error {
	// Drain stdin (DriverRequest JSON).
	_, _ = io.ReadAll(os.Stdin)

	root := os.Getenv("GOLANGCI_DRIVER_RUNFILES_ROOT")
	if root == "" {
		var err error
		root, err = runfilesRoot()
		if err != nil {
			return err
		}
	}
	raw, err := os.ReadFile(manifestPath)
	if err != nil {
		return err
	}
	var m manifest
	if err := json.Unmarshal(raw, &m); err != nil {
		return err
	}

	// Build prefix table sorted longest-first for directory mappings (cgo_out_dir, stdlib_cache, go_sdk).
	type prefixEntry struct {
		from string
		to   string
	}
	var prefixes []prefixEntry
	exactMap := make(map[string]string, len(m.PathMap))
	for k, v := range m.PathMap {
		resolved := resolveRunfile(root, v)
		exactMap[k] = resolved
		prefixes = append(prefixes, prefixEntry{from: k + "/", to: resolved + "/"})
	}
	sort.Slice(prefixes, func(i, j int) bool {
		return len(prefixes[i].from) > len(prefixes[j].from)
	})

	resolveTokenPath := func(p string) string {
		if p == "" {
			return ""
		}
		for _, tok := range []string{"__BAZEL_WORKSPACE__/", "__BAZEL_EXECROOT__/", "__BAZEL_OUTPUT_BASE__/"} {
			if strings.HasPrefix(p, tok) {
				p = strings.TrimPrefix(p, tok)
				break
			}
		}
		if hit, ok := exactMap[p]; ok {
			return hit
		}
		for _, pe := range prefixes {
			if strings.HasPrefix(p, pe.from) {
				return pe.to + strings.TrimPrefix(p, pe.from)
			}
		}
		return resolveRunfile(root, p)
	}

	resolveList := func(in []string) []string {
		out := make([]string, 0, len(in))
		for _, p := range in {
			out = append(out, resolveTokenPath(p))
		}
		return out
	}

	pkgsByID := map[string]*flatPackage{}
	stdlibByPath := map[string]*flatPackage{}

	// Load stdlib.pkg.json (NDJSON).
	stdlibData, err := os.ReadFile(resolveRunfile(root, m.StdlibJSON))
	if err != nil {
		return fmt.Errorf("read stdlib json: %w", err)
	}
	dec := json.NewDecoder(bytes.NewReader(stdlibData))
	for dec.More() {
		var pkg flatPackage
		if err := dec.Decode(&pkg); err != nil {
			return fmt.Errorf("decode stdlib json: %w", err)
		}
		pkg.GoFiles = resolveList(pkg.GoFiles)
		pkg.CompiledGoFiles = resolveList(pkg.CompiledGoFiles)
		pkg.OtherFiles = resolveList(pkg.OtherFiles)
		pkg.ExportFile = resolveTokenPath(pkg.ExportFile)
		pkg.Standard = true
		pkgsByID[pkg.ID] = &pkg
		stdlibByPath[pkg.PkgPath] = &pkg
	}

	buildCtx := build.Default
	buildCtx.GOOS = m.Goos
	buildCtx.GOARCH = m.Goarch
	buildCtx.CgoEnabled = true
	buildCtx.BuildTags = append([]string{}, m.BuildTags...)
	fset := token.NewFileSet()

	// Load rules_go pkg.json files.
	for _, pj := range m.PkgJSONs {
		data, err := os.ReadFile(resolveRunfile(root, pj))
		if err != nil {
			return fmt.Errorf("read pkg json %s: %w", pj, err)
		}
		var pkg flatPackage
		if err := json.Unmarshal(data, &pkg); err != nil {
			return fmt.Errorf("decode pkg json %s: %w", pj, err)
		}
		pkg.GoFiles = resolveList(pkg.GoFiles)
		pkg.CompiledGoFiles = resolveList(pkg.CompiledGoFiles)
		pkg.OtherFiles = resolveList(pkg.OtherFiles)
		pkg.ExportFile = resolveTokenPath(pkg.ExportFile)
		if len(pkg.CompiledGoFiles) == 0 {
			pkg.CompiledGoFiles = pkg.GoFiles
		}
		if pkg.Imports == nil {
			pkg.Imports = map[string]string{}
		}

		var matchedGo []string
		for _, f := range pkg.GoFiles {
			ok, err := buildCtx.MatchFile(filepath.Dir(f), filepath.Base(f))
			if err != nil {
				return fmt.Errorf("match go file %s (%s): %w", f, pkg.ID, err)
			}
			if ok {
				matchedGo = append(matchedGo, f)
			}
		}
		pkg.GoFiles = matchedGo

		rewriteDir := os.Getenv("GOLANGCI_DRIVER_CGO_REWRITE_DIR")
		var matchedCompiled []string
		for idx, f := range pkg.CompiledGoFiles {
			if strings.Contains(f, ".cgo/") {
				if rewriteDir != "" {
					dst, err := rewriteCgoLineDirectives(f, root, filepath.Join(rewriteDir, pkg.PkgPath, fmt.Sprintf("%d_%s", idx, filepath.Base(f))))
					if err != nil {
						return err
					}
					matchedCompiled = append(matchedCompiled, dst)
				} else {
					matchedCompiled = append(matchedCompiled, f)
				}
				continue
			}
			ok, err := buildCtx.MatchFile(filepath.Dir(f), filepath.Base(f))
			if err != nil {
				return fmt.Errorf("match compiled go file %s (%s): %w", f, pkg.ID, err)
			}
			if ok {
				matchedCompiled = append(matchedCompiled, f)
			}
		}
		pkg.CompiledGoFiles = matchedCompiled

		// Populate package Name and stdlib Imports from CompiledGoFiles.
		for _, f := range pkg.CompiledGoFiles {
			parsed, err := parser.ParseFile(fset, f, nil, parser.ImportsOnly)
			if err != nil {
				return fmt.Errorf("parse imports %s (%s): %w", f, pkg.ID, err)
			}
			if pkg.Name == "" && parsed.Name != nil {
				pkg.Name = parsed.Name.Name
			}
			for _, imp := range parsed.Imports {
				impPath, err := strconv.Unquote(imp.Path.Value)
				if err != nil {
					return fmt.Errorf("unquote import %s in %s (%s): %w", imp.Path.Value, f, pkg.ID, err)
				}
				if _, exists := pkg.Imports[impPath]; !exists {
					if stdPkg, ok := stdlibByPath[impPath]; ok {
						pkg.Imports[impPath] = stdPkg.ID
					}
				}
			}
		}
		pkgsByID[pkg.ID] = &pkg
	}

	var allPkgs []*flatPackage
	for _, p := range pkgsByID {
		allPkgs = append(allPkgs, p)
	}
	sort.Slice(allPkgs, func(i, j int) bool { return allPkgs[i].ID < allPkgs[j].ID })

	var roots []string
	for _, id := range m.RootIDs {
		if pkg, ok := pkgsByID[id]; ok && len(pkg.CompiledGoFiles) > 0 {
			roots = append(roots, id)
		}
	}

	resp := driverResponse{
		NotHandled: false,
		Compiler:   "gc",
		Arch:       m.Goarch,
		Roots:      roots,
		Packages:   allPkgs,
	}
	return json.NewEncoder(os.Stdout).Encode(resp)
}

func targetPatterns(rootIDs []string) ([]string, error) {
	seen := make(map[string]struct{}, len(rootIDs))
	patterns := make([]string, 0, len(rootIDs))
	for _, id := range rootIDs {
		trimmed := strings.TrimLeft(id, "@")
		if !strings.HasPrefix(trimmed, "//") {
			return nil, fmt.Errorf("unexpected root target label %q", id)
		}
		pkg, _, _ := strings.Cut(strings.TrimPrefix(trimmed, "//"), ":")
		pattern := "."
		if pkg != "" {
			pattern = "./" + pkg
		}
		if _, ok := seen[pattern]; ok {
			continue
		}
		seen[pattern] = struct{}{}
		patterns = append(patterns, pattern)
	}
	if len(patterns) == 0 {
		return nil, fmt.Errorf("manifest contains no root_ids")
	}
	sort.Strings(patterns)
	return patterns, nil
}

var cgoLineDirectiveRE = regexp.MustCompile(`(//line |/\*line )([^:\s*]+)(:)`)

func rewriteCgoLineDirectives(srcPath, root, dstPath string) (string, error) {
	data, err := os.ReadFile(srcPath)
	if err != nil {
		return "", err
	}
	rewritten := cgoLineDirectiveRE.ReplaceAllStringFunc(string(data), func(match string) string {
		parts := cgoLineDirectiveRE.FindStringSubmatch(match)
		if len(parts) != 4 {
			return match
		}
		prefix, filePart, colon := parts[1], parts[2], parts[3]
		if filepath.IsAbs(filePart) {
			return match
		}
		candidate := filepath.Join(root, filePart)
		if _, statErr := os.Stat(candidate); statErr == nil {
			return prefix + candidate + colon
		}
		return match
	})
	if strings.HasPrefix(filepath.Base(srcPath), "_cgo_") && !strings.HasPrefix(rewritten, "// Code generated") {
		rewritten = "// Code generated by cgo; DO NOT EDIT.\n\n" + rewritten
	}
	if err := os.MkdirAll(filepath.Dir(dstPath), 0o755); err != nil {
		return "", err
	}
	if err := os.WriteFile(dstPath, []byte(rewritten), 0o644); err != nil {
		return "", err
	}
	return dstPath, nil
}
