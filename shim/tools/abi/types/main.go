package main

import (
	"encoding/json"
	"fmt"
	"go/ast"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"os"
	"path/filepath"
	"sort"
)

type sourcePackage struct {
	ImportPath string
	Dir        string
	GoFiles    []string
	Export     string
}

type field struct {
	Path       string `json:"path"`
	GoType     string `json:"go_type"`
	Underlying string `json:"underlying"`
	Size       int64  `json:"size"`
	Align      int64  `json:"align"`
	Offset     int64  `json:"offset"`
}

func walk(out *[]field, prefix string, t types.Type, start int64, sizes types.Sizes) {
	s, ok := t.Underlying().(*types.Struct)
	if !ok {
		panic("not a structure")
	}
	vars := make([]*types.Var, s.NumFields())
	for i := range vars {
		vars[i] = s.Field(i)
	}
	offsets := sizes.Offsetsof(vars)
	for i, v := range vars {
		if v.Name() == "_" {
			continue
		}
		key := prefix + "_" + v.Name()
		*out = append(*out, field{key, types.TypeString(v.Type(), nil), types.TypeString(v.Type().Underlying(), nil), sizes.Sizeof(v.Type()), sizes.Alignof(v.Type()), start + offsets[i]})
		if _, ok := v.Type().Underlying().(*types.Struct); ok {
			walk(out, key, v.Type(), start+offsets[i], sizes)
		}
	}
}

func main() {
	if len(os.Args) != 3 {
		panic("usage: type-schema EXPORT_CLOSURE OUTPUT")
	}
	f, err := os.Open(os.Args[1])
	if err != nil {
		panic(err)
	}
	defer f.Close()
	decoder := json.NewDecoder(f)
	packages := map[string]sourcePackage{}
	for {
		var p sourcePackage
		err := decoder.Decode(&p)
		if err == io.EOF {
			break
		}
		if err != nil {
			panic(err)
		}
		packages[p.ImportPath] = p
	}
	sizes := types.SizesFor("gc", "arm64")
	result := map[string]any{}
	for path, roots := range map[string][]string{
		"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg": {"Msg", "ThreadContext"},
		"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap":        {"contextQueue", "queuedContext", "syscallSentryMessage", "syscallStubMessage"},
	} {
		p := packages[path]
		fset := token.NewFileSet()
		files := make([]*ast.File, 0, len(p.GoFiles))
		for _, name := range p.GoFiles {
			f, err := parser.ParseFile(fset, filepath.Join(p.Dir, name), nil, 0)
			if err != nil {
				panic(err)
			}
			files = append(files, f)
		}
		lookup := func(path string) (io.ReadCloser, error) {
			p, ok := packages[path]
			if !ok {
				return nil, fmt.Errorf("missing export %s", path)
			}
			return os.Open(p.Export)
		}
		conf := types.Config{Importer: importer.ForCompiler(fset, "gc", lookup), Sizes: sizes, IgnoreFuncBodies: true}
		pkg, err := conf.Check(path, fset, files, nil)
		if err != nil {
			panic(err)
		}
		record := map[string]any{}
		for _, name := range roots {
			t := pkg.Scope().Lookup(name).Type()
			var fields []field
			walk(&fields, name, t, 0, sizes)
			record[name] = map[string]any{"size": sizes.Sizeof(t), "align": sizes.Alignof(t), "fields": fields}
		}
		constants := map[string]any{}
		names := pkg.Scope().Names()
		sort.Strings(names)
		for _, name := range names {
			if c, ok := pkg.Scope().Lookup(name).(*types.Const); ok {
				constants[name] = map[string]string{"type": types.TypeString(c.Type(), nil), "underlying": types.TypeString(c.Type().Underlying(), nil), "value": c.Val().ExactString()}
			}
		}
		record["constants"] = constants
		result[path] = record
	}
	data, err := json.MarshalIndent(result, "", "  ")
	if err != nil {
		panic(err)
	}
	if err := os.WriteFile(os.Args[2], append(data, '\n'), 0600); err != nil {
		panic(err)
	}
}
