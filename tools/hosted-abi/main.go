// Command hosted-abi writes the Rust constants for the systrap shared-memory
// layout that the hosted executor shares with the Sentry.
//
// The layout comes from the android/arm64 type information of the systrap copy
// in runtime/sentry; types.SizesFor("gc", "arm64") matches the gc compiler.
package main

import (
	"bytes"
	"flag"
	"fmt"
	"go/ast"
	"go/build"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"io/fs"
	"maps"
	"os"
	"path"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

const systrap = "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap"

// packageSpec names the shared structures and the constants the executor uses;
// add a constant here when Rust starts to consume it.
type packageSpec struct {
	importPath string
	types      []string
	constants  []string
}

var specs = []packageSpec{
	{
		importPath: systrap,
		types:      []string{"contextQueue", "queuedContext", "syscallSentryMessage", "syscallStubMessage"},
		constants: []string{
			"contextQueueIndexShift", "hostedContextRegionOffset", "hostedStubEndOffset",
			"hostedStubStart", "hostedSysmsgStack", "invalidContextID", "invalidThreadID",
			"maxContextQueueEntries", "maxGuestContexts", "syscallStubMessageOffset",
		},
	},
	{
		importPath: systrap + "/sysmsg",
		types:      []string{"Msg", "ThreadContext"},
		constants: []string{
			"AllocatedSizeofThreadContextStruct", "ContextStateFault", "ContextStateNone",
			"ContextStateSyscallTrap", "ContextStateUnexpectedDeath", "GuardSize",
			"MsgOffsetFromSharedStack", "PerThreadMemSize", "PerThreadPrivateStackOffset",
			"PerThreadPrivateStackSize", "PerThreadSharedStackOffset", "PerThreadSharedStackSize",
			"SpinningQueueMemSize", "ThreadStateAsleep", "ThreadStateInitializing",
			"ThreadStateNone", "ThreadStatePrep",
		},
	},
}

var rustTypes = map[string]string{
	"uint32": "u32", "int32": "i32", "uint64": "u64", "int64": "i64",
	"uintptr": "usize", "int": "isize", "uint": "usize", "untyped int": "i64",
}

type stringList []string

func (s *stringList) String() string { return strings.Join(*s, ",") }
func (s *stringList) Set(v string) error {
	*s = append(*s, v)
	return nil
}

func main() {
	systrapDir := flag.String("systrap-dir", "", "directory containing systrap package Go sources")
	sysmsgDir := flag.String("sysmsg-dir", "", "directory containing systrap/sysmsg Go sources")
	stdlibPkgDir := flag.String("stdlib-pkg-dir", "", "rules_go GoStdLib pkg directory")
	outputPath := flag.String("out", "", "output Rust file path")
	var exportFlags stringList
	flag.Var(&exportFlags, "export", "importpath=path.x mapping from rules_go GoArchive")
	flag.Parse()

	if *systrapDir == "" || *sysmsgDir == "" || *stdlibPkgDir == "" || *outputPath == "" {
		fail(fmt.Errorf("usage: hosted-abi -systrap-dir DIR -sysmsg-dir DIR -stdlib-pkg-dir DIR -out FILE [-export pkg=file.x]..."))
	}

	exports := make(map[string]string, len(exportFlags))
	for _, entry := range exportFlags {
		impPath, filePath, ok := strings.Cut(entry, "=")
		if !ok || impPath == "" || filePath == "" {
			fail(fmt.Errorf("invalid -export %q (expected importpath=file)", entry))
		}
		exports[impPath] = filePath
	}
	stdlibArchives, err := indexStdlib(*stdlibPkgDir)
	if err != nil {
		fail(err)
	}

	dirs := map[string]string{
		systrap:             *systrapDir,
		systrap + "/sysmsg": *sysmsgDir,
	}
	output, err := generate(dirs, exports, stdlibArchives)
	if err != nil {
		fail(err)
	}
	if err := os.MkdirAll(filepath.Dir(*outputPath), 0o755); err != nil {
		fail(err)
	}
	if err := os.WriteFile(*outputPath, output, 0o644); err != nil {
		fail(err)
	}
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "hosted-abi:", err)
	os.Exit(1)
}

func indexStdlib(pkgRoot string) (map[string]string, error) {
	entries, err := os.ReadDir(pkgRoot)
	if err != nil {
		return nil, fmt.Errorf("read stdlib pkg dir %s: %w", pkgRoot, err)
	}
	archives := map[string]string{}
	for _, entry := range entries {
		if !entry.IsDir() || entry.Name() == "include" || entry.Name() == "tool" {
			continue
		}
		targetRoot := filepath.Join(pkgRoot, entry.Name())
		err := filepath.WalkDir(targetRoot, func(p string, d fs.DirEntry, walkErr error) error {
			if walkErr != nil {
				return walkErr
			}
			if d.IsDir() || !strings.HasSuffix(p, ".a") {
				return nil
			}
			rel, err := filepath.Rel(targetRoot, p)
			if err != nil {
				return err
			}
			impPath := strings.TrimSuffix(filepath.ToSlash(rel), ".a")
			archives[impPath] = p
			return nil
		})
		if err != nil {
			return nil, err
		}
	}
	return archives, nil
}

type declaration struct {
	file   *ast.File
	syntax *ast.GenDecl
}

type source struct {
	files        []*ast.File
	declarations map[string]*declaration
}

func readSource(fset *token.FileSet, dir string) (*source, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	context := build.Default
	context.GOOS, context.GOARCH, context.CgoEnabled = "android", "arm64", false
	context.BuildTags = []string{"rosetta_mobile_assets"}
	result := &source{declarations: map[string]*declaration{}}
	for _, entry := range entries {
		name := entry.Name()
		// Stateify files only contain save/restore methods, not ABI declarations.
		if entry.IsDir() || !strings.HasSuffix(name, ".go") || strings.HasSuffix(name, "_test.go") ||
			strings.HasSuffix(name, "_state_autogen.go") {
			continue
		}
		matches, err := context.MatchFile(dir, name)
		if err != nil {
			return nil, err
		}
		if !matches {
			continue
		}
		file, err := parser.ParseFile(fset, filepath.Join(dir, name), nil, 0)
		if err != nil {
			return nil, err
		}
		result.indexFile(file)
		result.files = append(result.files, file)
	}
	return result, nil
}

func (s *source) indexFile(file *ast.File) {
	layout4K := extractLayout4K(file)
	var declarations []ast.Decl
	for _, decl := range file.Decls {
		group, ok := decl.(*ast.GenDecl)
		if !ok || (group.Tok != token.TYPE && group.Tok != token.CONST && group.Tok != token.VAR) {
			continue
		}
		if group.Tok == token.VAR {
			for _, spec := range group.Specs {
				vs := spec.(*ast.ValueSpec)
				if len(vs.Names) != len(vs.Values) {
					continue
				}
				for i, name := range vs.Names {
					expr := constExpr4K(vs.Values[i], layout4K)
					if expr == nil {
						continue
					}
					synth := &ast.GenDecl{
						Tok: token.CONST,
						Specs: []ast.Spec{&ast.ValueSpec{
							Names:  []*ast.Ident{name},
							Values: []ast.Expr{expr},
						}},
					}
					s.declarations[name.Name] = &declaration{file, synth}
					declarations = append(declarations, synth)
				}
			}
			continue
		}
		if group.Tok == token.CONST {
			// Keep the whole group to preserve iota positions and inherited expressions.
			d := &declaration{file, group}
			for _, spec := range group.Specs {
				for _, name := range spec.(*ast.ValueSpec).Names {
					s.declarations[name.Name] = d
				}
			}
			declarations = append(declarations, group)
			continue
		}
		for _, spec := range group.Specs {
			individual := *group
			individual.Specs = []ast.Spec{spec}
			s.declarations[spec.(*ast.TypeSpec).Name.Name] = &declaration{file, &individual}
			declarations = append(declarations, &individual)
		}
	}
	file.Decls = declarations
}

func extractLayout4K(file *ast.File) map[string]ast.Expr {
	fields := map[string]ast.Expr{}
	for _, decl := range file.Decls {
		group, ok := decl.(*ast.GenDecl)
		if !ok || group.Tok != token.VAR {
			continue
		}
		for _, spec := range group.Specs {
			vs := spec.(*ast.ValueSpec)
			for i, name := range vs.Names {
				if name.Name != "threadMemLayouts" || i >= len(vs.Values) {
					continue
				}
				lit, ok := vs.Values[i].(*ast.CompositeLit)
				if !ok {
					continue
				}
				for _, elt := range lit.Elts {
					kv, ok := elt.(*ast.KeyValueExpr)
					if !ok {
						continue
					}
					key, ok := kv.Key.(*ast.Ident)
					if !ok || key.Name != "pageSize4K" {
						continue
					}
					inner, ok := kv.Value.(*ast.CompositeLit)
					if !ok {
						continue
					}
					for _, f := range inner.Elts {
						fkv, ok := f.(*ast.KeyValueExpr)
						if !ok {
							continue
						}
						fname, ok := fkv.Key.(*ast.Ident)
						if ok {
							fields[fname.Name] = fkv.Value
						}
					}
				}
			}
		}
	}
	return fields
}

func constExpr4K(expr ast.Expr, layout4K map[string]ast.Expr) ast.Expr {
	switch e := expr.(type) {
	case *ast.BasicLit:
		return e
	case *ast.ParenExpr:
		if inner := constExpr4K(e.X, layout4K); inner != nil {
			return &ast.ParenExpr{X: inner}
		}
	case *ast.UnaryExpr:
		if inner := constExpr4K(e.X, layout4K); inner != nil {
			return &ast.UnaryExpr{Op: e.Op, X: inner}
		}
	case *ast.BinaryExpr:
		x, y := constExpr4K(e.X, layout4K), constExpr4K(e.Y, layout4K)
		if x != nil && y != nil {
			return &ast.BinaryExpr{X: x, Op: e.Op, Y: y}
		}
	case *ast.CallExpr:
		if ident, ok := e.Fun.(*ast.Ident); ok && ident.Name == "uintptr" && len(e.Args) == 1 {
			return constExpr4K(e.Args[0], layout4K)
		}
	case *ast.SelectorExpr:
		if x, ok := e.X.(*ast.Ident); ok {
			if x.Name == "layout" {
				return layout4K[e.Sel.Name]
			}
			if x.Name == "hostarch" && e.Sel.Name == "PageSize" {
				return &ast.SelectorExpr{X: ast.NewIdent("hostarch"), Sel: ast.NewIdent("MinPageSize")}
			}
		}
	}
	return nil
}

func (s *source) selectDeclarations(roots []string) ([]*ast.File, error) {
	pending := append([]string{}, roots...)
	selected := map[*ast.GenDecl]bool{}
	imports := map[*ast.File]map[string]string{}
	for len(pending) != 0 {
		name := pending[0]
		pending = pending[1:]
		decl, ok := s.declarations[name]
		if !ok {
			return nil, fmt.Errorf("ABI declaration %s not found", name)
		}
		if selected[decl.syntax] {
			continue
		}
		selected[decl.syntax] = true
		names, used, err := decl.references()
		if err != nil {
			return nil, err
		}
		for _, name := range names {
			if _, ok := s.declarations[name]; ok {
				pending = append(pending, name)
			}
		}
		if imports[decl.file] == nil {
			imports[decl.file] = map[string]string{}
		}
		maps.Copy(imports[decl.file], used)
	}
	var files []*ast.File
	for _, file := range s.files {
		if _, ok := imports[file]; !ok {
			continue
		}
		filtered := *file
		filtered.Decls, filtered.Imports = nil, nil
		for _, spec := range file.Imports {
			name, _, err := importName(spec)
			if err != nil {
				return nil, err
			}
			if _, ok := imports[file][name]; ok {
				filtered.Imports = append(filtered.Imports, spec)
				filtered.Decls = append(filtered.Decls, &ast.GenDecl{Tok: token.IMPORT, Specs: []ast.Spec{spec}})
			}
		}
		for _, decl := range file.Decls {
			if selected[decl.(*ast.GenDecl)] {
				filtered.Decls = append(filtered.Decls, decl)
			}
		}
		files = append(files, &filtered)
	}
	return files, nil
}

func importName(spec *ast.ImportSpec) (string, string, error) {
	importPath, err := strconv.Unquote(spec.Path.Value)
	if err != nil {
		return "", "", err
	}
	name := path.Base(importPath)
	if spec.Name != nil {
		name = spec.Name.Name
	}
	return name, importPath, nil
}

func (d *declaration) references() ([]string, map[string]string, error) {
	imports := map[string]string{}
	for _, spec := range d.file.Imports {
		name, path, err := importName(spec)
		if err != nil {
			return nil, nil, err
		}
		imports[name] = path
	}
	var names []string
	used := map[string]string{}
	var visit func(ast.Node) bool
	visit = func(node ast.Node) bool {
		switch node := node.(type) {
		case *ast.Field:
			// Field names are not references.
			ast.Inspect(node.Type, visit)
			return false
		case *ast.SelectorExpr:
			ast.Inspect(node.X, visit)
			return false
		case *ast.Ident:
			if path, ok := imports[node.Name]; ok {
				used[node.Name] = path
			} else {
				names = append(names, node.Name)
			}
		}
		return true
	}
	for _, spec := range d.syntax.Specs {
		switch spec := spec.(type) {
		case *ast.TypeSpec:
			ast.Inspect(spec.Type, visit)
		case *ast.ValueSpec:
			if spec.Type != nil {
				ast.Inspect(spec.Type, visit)
			}
			for _, value := range spec.Values {
				ast.Inspect(value, visit)
			}
		}
	}
	return names, used, nil
}

type line struct {
	key, rust string
}

type measure struct {
	name  string
	value int64
}

func generate(dirs, exports, stdlibArchives map[string]string) ([]byte, error) {
	fset := token.NewFileSet()
	inputs := make([][]*ast.File, len(specs))
	for i, spec := range specs {
		source, err := readSource(fset, dirs[spec.importPath])
		if err != nil {
			return nil, err
		}
		roots := append(append([]string{}, spec.types...), spec.constants...)
		files, err := source.selectDeclarations(roots)
		if err != nil {
			return nil, fmt.Errorf("%s: %w", spec.importPath, err)
		}
		inputs[i] = files
	}
	lookup := func(impPath string) (io.ReadCloser, error) {
		if f, ok := exports[impPath]; ok {
			return os.Open(f)
		}
		if f, ok := stdlibArchives[impPath]; ok {
			return os.Open(f)
		}
		return nil, fmt.Errorf("no export data for %s", impPath)
	}
	sizes := types.SizesFor("gc", "arm64")
	config := types.Config{Importer: importer.ForCompiler(fset, "gc", lookup), Sizes: sizes}
	var lines []line
	for i, spec := range specs {
		pkg, err := config.Check(spec.importPath, fset, inputs[i], nil)
		if err != nil {
			return nil, err
		}
		declarations, err := emitPackage(spec, pkg, sizes)
		if err != nil {
			return nil, err
		}
		lines = append(lines, declarations...)
	}
	return emitRust(lines)
}

func emitPackage(spec packageSpec, pkg *types.Package, sizes types.Sizes) ([]line, error) {
	var lines []line
	for _, name := range spec.types {
		t := pkg.Scope().Lookup(name).Type()
		prefix := upperSnake(name)
		lines = append(lines,
			line{name + ".", fmt.Sprintf("%s_SIZE: usize = %d", prefix, sizes.Sizeof(t))},
			line{name + ".", fmt.Sprintf("%s_ALIGN: usize = %d", prefix, sizes.Alignof(t))})
		lines = append(lines, fields(name, "", t, 0, sizes)...)
	}
	namespace := path.Base(spec.importPath)
	for _, name := range spec.constants {
		c, ok := pkg.Scope().Lookup(name).(*types.Const)
		if !ok {
			return nil, fmt.Errorf("%s.%s is not a constant", spec.importPath, name)
		}
		underlying := types.TypeString(c.Type().Underlying(), nil)
		rust, ok := rustTypes[underlying]
		if !ok {
			return nil, fmt.Errorf("%s.%s: no Rust type for %s", namespace, name, underlying)
		}
		lines = append(lines, line{"~" + namespace + "." + name,
			fmt.Sprintf("%s: %s = %s", upperSnake(namespace+"_"+name), rust, c.Val().ExactString())})
	}
	return lines, nil
}

func emitRust(lines []line) ([]byte, error) {
	// Structures sort by name and field path, then the package constants.
	sort.SliceStable(lines, func(i, j int) bool { return lines[i].key < lines[j].key })
	var out bytes.Buffer
	out.WriteString("// Code generated by tools/hosted-abi. DO NOT EDIT.\n")
	seen := map[string]bool{}
	for _, c := range lines {
		name := c.rust[:strings.IndexByte(c.rust, ':')]
		if seen[name] {
			return nil, fmt.Errorf("Rust constant name collision: %s", name)
		}
		seen[name] = true
		fmt.Fprintf(&out, "pub const %s;\n", c.rust)
	}
	return out.Bytes(), nil
}

// fields emits offset, size and alignment for every named field, recursing into
// nested structures; arrays also get their length and element size.
func fields(root, parent string, t types.Type, base int64, sizes types.Sizes) []line {
	s := t.Underlying().(*types.Struct)
	vars := make([]*types.Var, s.NumFields())
	for i := range vars {
		vars[i] = s.Field(i)
	}
	offsets := sizes.Offsetsof(vars)
	var result []line
	for i, v := range vars {
		if v.Name() == "_" {
			continue
		}
		field := parent + v.Name()
		prefix := upperSnake(root) + "_" + upperSnake(strings.ReplaceAll(field, ".", "_"))
		values := []measure{{"OFFSET", base + offsets[i]}, {"SIZE", sizes.Sizeof(v.Type())}, {"ALIGN", sizes.Alignof(v.Type())}}
		if array, ok := v.Type().Underlying().(*types.Array); ok {
			values = append(values, measure{"ARRAY_LEN", array.Len()}, measure{"ELEMENT_SIZE", sizes.Sizeof(array.Elem())})
		}
		for _, value := range values {
			result = append(result, line{root + "." + field, fmt.Sprintf("%s_%s: usize = %d", prefix, value.name, value.value)})
		}
		if _, ok := v.Type().Underlying().(*types.Struct); ok {
			result = append(result, fields(root, field+".", v.Type(), base+offsets[i], sizes)...)
		}
	}
	return result
}

var (
	wordStart = regexp.MustCompile(`(.)([A-Z][a-z]+)`)
	wordEnd   = regexp.MustCompile(`([a-z0-9])([A-Z])`)
)

func upperSnake(name string) string {
	return strings.ToUpper(wordEnd.ReplaceAllString(wordStart.ReplaceAllString(name, "${1}_${2}"), "${1}_${2}"))
}
