// Command hosted-abi writes the Rust constants for the systrap shared-memory
// layout that the hosted executor shares with the Sentry.
//
// The layout comes from the android/arm64 type information of the systrap copy
// in core; types.SizesFor("gc", "arm64") is the layout the gc compiler uses.
//
//	go run hosted-abi/main.go CORE_DIR OUTPUT
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/build"
	"go/constant"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"regexp"
	"sort"
	"strconv"
	"strings"
)

type packageSpec struct {
	importPath string
	dir        string
	types      []string
	constants  []string
}

func loadSpec(coreDir string) ([]packageSpec, error) {
	data, err := os.ReadFile(filepath.Join(coreDir, "go.mod"))
	if err != nil {
		return nil, err
	}
	module := ""
	for _, line := range strings.Split(string(data), "\n") {
		if fields := strings.Fields(line); len(fields) == 2 && fields[0] == "module" {
			module = fields[1]
			break
		}
	}
	if module == "" {
		return nil, fmt.Errorf("%s/go.mod: no module line", coreDir)
	}
	systrap := module + "/pkg/sentry/platform/systrap"
	dir := filepath.Join(coreDir, "pkg/sentry/platform/systrap")
	return []packageSpec{
		{
			importPath: systrap,
			dir:        dir,
			types:      []string{"contextQueue", "queuedContext", "syscallSentryMessage", "syscallStubMessage"},
			constants: []string{
				"contextQueueIndexShift", "invalidContextID", "invalidThreadID",
				"maxContextQueueEntries", "maxGuestContexts", "syscallStubMessageOffset",
			},
		},
		{
			importPath: systrap + "/sysmsg",
			dir:        filepath.Join(dir, "sysmsg"),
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
	}, nil
}

var rustTypes = map[string]string{
	"uint32": "u32", "int32": "i32", "uint64": "u64", "int64": "i64",
	"uintptr": "usize", "int": "isize", "uint": "usize", "untyped int": "i64",
}

type listedPackage struct {
	ImportPath string
	Export     string
}

func main() {
	if len(os.Args) != 3 {
		fail(fmt.Errorf("usage: hosted-abi CORE_DIR OUTPUT"))
	}
	s, err := loadSpec(os.Args[1])
	if err != nil {
		fail(err)
	}
	output, err := generate(os.Args[1], s)
	if err != nil {
		fail(err)
	}
	if err := os.WriteFile(os.Args[2], output, 0o644); err != nil {
		fail(err)
	}
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "hosted-abi:", err)
	os.Exit(1)
}

func listExports(core string, imports []string) (map[string]listedPackage, error) {
	goCommand := os.Getenv("GO")
	if goCommand == "" {
		goCommand = "go"
	}
	command := exec.Command(goCommand, append([]string{"list", "-export", "-deps", "-json", "-tags=rosetta_mobile_assets"}, imports...)...)
	command.Dir = core
	command.Env = append(os.Environ(), "GOOS=android", "GOARCH=arm64", "CGO_ENABLED=0", "GOFLAGS=")
	var stderr bytes.Buffer
	command.Stderr = &stderr
	out, err := command.Output()
	if err != nil {
		return nil, fmt.Errorf("go list %v: %w\n%s", imports, err, stderr.Bytes())
	}
	result := map[string]listedPackage{}
	decoder := json.NewDecoder(bytes.NewReader(out))
	for {
		var p listedPackage
		if err := decoder.Decode(&p); err == io.EOF {
			return result, nil
		} else if err != nil {
			return nil, err
		}
		result[p.ImportPath] = p
	}
}

type declaration struct {
	file   *ast.File
	syntax *ast.GenDecl
}

type source struct {
	files        []*ast.File
	declarations map[string][]*declaration
}

func readSource(fset *token.FileSet, dir string) (*source, error) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return nil, err
	}
	context := build.Default
	context.GOOS, context.GOARCH, context.CgoEnabled = "android", "arm64", false
	context.BuildTags = []string{"rosetta_mobile_assets"}
	result := &source{declarations: map[string][]*declaration{}}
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
	var declarations []ast.Decl
	for _, decl := range file.Decls {
		group, ok := decl.(*ast.GenDecl)
		if !ok || (group.Tok != token.TYPE && group.Tok != token.CONST) {
			continue
		}
		if group.Tok == token.CONST {
			// Keep the whole group to preserve iota positions and inherited expressions.
			d := &declaration{file, group}
			for _, spec := range group.Specs {
				for _, name := range spec.(*ast.ValueSpec).Names {
					s.declarations[name.Name] = append(s.declarations[name.Name], d)
				}
			}
			declarations = append(declarations, group)
			continue
		}
		for _, spec := range group.Specs {
			individual := *group
			individual.Specs = []ast.Spec{spec}
			name := spec.(*ast.TypeSpec).Name.Name
			s.declarations[name] = append(s.declarations[name], &declaration{file, &individual})
			declarations = append(declarations, &individual)
		}
	}
	file.Decls = declarations
}

func (s *source) selectDeclarations(roots []string) ([]*ast.File, []string, error) {
	pending := append([]string{}, roots...)
	selected := map[*ast.GenDecl]bool{}
	imports := map[*ast.File]map[string]string{}
	for len(pending) != 0 {
		name := pending[0]
		pending = pending[1:]
		declarations, ok := s.declarations[name]
		if !ok {
			return nil, nil, fmt.Errorf("ABI declaration %s not found", name)
		}
		if len(declarations) != 1 {
			return nil, nil, fmt.Errorf("ABI declaration %s is declared %d times", name, len(declarations))
		}
		decl := declarations[0]
		if selected[decl.syntax] {
			continue
		}
		selected[decl.syntax] = true
		names, used, err := decl.references()
		if err != nil {
			return nil, nil, err
		}
		for _, name := range names {
			if _, ok := s.declarations[name]; ok {
				pending = append(pending, name)
			}
		}
		if imports[decl.file] == nil {
			imports[decl.file] = map[string]string{}
		}
		for name, path := range used {
			imports[decl.file][name] = path
		}
	}
	var files []*ast.File
	dependencies := map[string]bool{}
	for _, file := range s.files {
		if _, ok := imports[file]; !ok {
			continue
		}
		filtered := *file
		filtered.Decls, filtered.Imports = nil, nil
		for _, spec := range file.Imports {
			name, path, err := importName(spec)
			if err != nil {
				return nil, nil, err
			}
			if _, ok := imports[file][name]; ok {
				filtered.Imports = append(filtered.Imports, spec)
				filtered.Decls = append(filtered.Decls, &ast.GenDecl{Tok: token.IMPORT, Specs: []ast.Spec{spec}})
				dependencies[path] = true
			}
		}
		for _, decl := range file.Decls {
			if selected[decl.(*ast.GenDecl)] {
				filtered.Decls = append(filtered.Decls, decl)
			}
		}
		files = append(files, &filtered)
	}
	paths := make([]string, 0, len(dependencies))
	for path := range dependencies {
		paths = append(paths, path)
	}
	sort.Strings(paths)
	return files, paths, nil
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
		if name == "." {
			return nil, nil, fmt.Errorf("ABI declarations cannot use dot import %s", path)
		}
		imports[name] = path
	}
	var names []string
	used := map[string]string{}
	locals := map[string]bool{}
	var visit func(ast.Node) bool
	visit = func(node ast.Node) bool {
		switch node := node.(type) {
		case *ast.Field:
			ast.Inspect(node.Type, visit)
			return false
		case *ast.SelectorExpr:
			ast.Inspect(node.X, visit)
			return false
		case *ast.Ident:
			if !locals[node.Name] {
				if path, ok := imports[node.Name]; ok {
					used[node.Name] = path
				} else {
					names = append(names, node.Name)
				}
			}
		}
		return true
	}
	for _, spec := range d.syntax.Specs {
		switch spec := spec.(type) {
		case *ast.TypeSpec:
			if spec.TypeParams != nil {
				for _, field := range spec.TypeParams.List {
					for _, name := range field.Names {
						locals[name.Name] = true
					}
				}
				ast.Inspect(spec.TypeParams, visit)
			}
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

func generate(core string, specs []packageSpec) ([]byte, error) {
	fset := token.NewFileSet()
	inputs := make([][]*ast.File, len(specs))
	imports := map[string]bool{}
	for i, spec := range specs {
		source, err := readSource(fset, spec.dir)
		if err != nil {
			return nil, err
		}
		roots := append(append([]string{}, spec.types...), spec.constants...)
		files, dependencies, err := source.selectDeclarations(roots)
		if err != nil {
			return nil, fmt.Errorf("%s: %w", spec.importPath, err)
		}
		inputs[i] = files
		for _, dependency := range dependencies {
			imports[dependency] = true
		}
	}
	dependencies := make([]string, 0, len(imports))
	for dependency := range imports {
		dependencies = append(dependencies, dependency)
	}
	sort.Strings(dependencies)
	exports := map[string]listedPackage{}
	if len(dependencies) != 0 {
		var err error
		exports, err = listExports(core, dependencies)
		if err != nil {
			return nil, err
		}
	}
	lookup := func(path string) (io.ReadCloser, error) {
		dependency, ok := exports[path]
		if !ok || dependency.Export == "" {
			return nil, fmt.Errorf("no export data for %s", path)
		}
		return os.Open(dependency.Export)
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
		object, ok := pkg.Scope().Lookup(name).(*types.TypeName)
		if !ok {
			return nil, fmt.Errorf("%s.%s is not a type", spec.importPath, name)
		}
		t := object.Type()
		if _, ok := t.Underlying().(*types.Struct); !ok {
			return nil, fmt.Errorf("%s.%s is not a struct: %s", spec.importPath, name, t)
		}
		prefix := upperSnake(name)
		lines = append(lines,
			line{name + ".", fmt.Sprintf("%s_SIZE: usize = %d", prefix, sizes.Sizeof(t))},
			line{name + ".", fmt.Sprintf("%s_ALIGN: usize = %d", prefix, sizes.Alignof(t))})
		lines = append(lines, fields(name, "", t, 0, sizes)...)
	}
	namespace := path.Base(spec.importPath)
	for _, name := range spec.constants {
		c, ok := pkg.Scope().Lookup(name).(*types.Const)
		if !ok || c.Val().Kind() != constant.Int {
			return nil, fmt.Errorf("%s.%s is not an integer constant", spec.importPath, name)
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
	out.WriteString("// Code generated by shim/tools/hosted-abi. DO NOT EDIT.\n")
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
