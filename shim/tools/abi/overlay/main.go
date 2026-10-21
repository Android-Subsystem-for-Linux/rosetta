package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/format"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"sort"
)

type definition struct {
	name, path string
	fields     *ast.StructType
}

func declarations(path string) map[string]definition {
	f, err := parser.ParseFile(token.NewFileSet(), path, nil, 0)
	if err != nil {
		panic(err)
	}
	result := map[string]definition{}
	for _, declaration := range f.Decls {
		g, ok := declaration.(*ast.GenDecl)
		if !ok || g.Tok != token.TYPE {
			continue
		}
		for _, spec := range g.Specs {
			t := spec.(*ast.TypeSpec)
			if s, ok := t.Type.(*ast.StructType); ok {
				result[t.Name.Name] = definition{t.Name.Name, path, s}
			}
		}
	}
	return result
}

func fields(out *bytes.Buffer, root, path, selection, parent string, d definition, nested map[string]definition) {
	for _, f := range d.fields.Fields.List {
		if len(f.Names) == 0 {
			panic("new embedded field requires explicit review")
		}
		for _, name := range f.Names {
			if name.Name == "_" {
				continue
			}
			key := path + "_" + name.Name
			expr := selection + "." + name.Name
			fmt.Fprintf(out, "const ShimABI_%s_Offset = %s + unsafe.Offsetof(%s)\n", key, parent, expr)
			fmt.Fprintf(out, "const ShimABI_%s_Size = unsafe.Sizeof(%s)\n", key, expr)
			fmt.Fprintf(out, "const ShimABI_%s_Align = unsafe.Alignof(%s)\n", key, expr)
			if _, ok := f.Type.(*ast.ArrayType); ok {
				fmt.Fprintf(out, "const ShimABI_%s_Length = len(%s)\n", key, expr)
				fmt.Fprintf(out, "const ShimABI_%s_ElementSize = unsafe.Sizeof(%s[0])\n", key, expr)
			}
			if sel, ok := f.Type.(*ast.SelectorExpr); ok {
				if next, ok := nested[sel.Sel.Name]; ok {
					fields(out, root, key, expr, "ShimABI_"+key+"_Offset", next, nested)
				}
			}
		}
	}
}

func main() {
	if len(os.Args) != 3 {
		panic("usage: generate-overlay REPO OUT")
	}
	repo, outdir := os.Args[1], os.Args[2]
	nested := map[string]definition{}
	for _, source := range []string{"ptrace_arm64.go", "signal.go"} {
		for name, d := range declarations(filepath.Join(repo, "third_party/gvisor/pkg/abi/linux", source)) {
			nested[name] = d
		}
	}
	groups := []struct {
		name, pkg string
		roots     map[string]string
	}{
		{"sysmsg", "core/pkg/sentry/platform/systrap/sysmsg", map[string]string{"Msg": "sysmsg.go", "ThreadContext": "sysmsg.go"}},
		{"systrap", "core/pkg/sentry/platform/systrap", map[string]string{"contextQueue": "context_queue.go", "queuedContext": "context_queue.go", "syscallSentryMessage": "syscall_thread_defs.go", "syscallStubMessage": "syscall_thread_defs.go"}},
	}
	overlay := map[string]string{}
	for _, g := range groups {
		var text bytes.Buffer
		fmt.Fprintf(&text, "// Code generated from existing Go declarations. DO NOT EDIT.\npackage %s\nimport \"unsafe\"\n", g.name)
		roots := make([]string, 0, len(g.roots))
		for root := range g.roots {
			roots = append(roots, root)
		}
		sort.Strings(roots)
		for _, root := range roots {
			file := g.roots[root]
			d, ok := declarations(filepath.Join(repo, g.pkg, file))[root]
			if !ok {
				panic("root missing " + root)
			}
			fmt.Fprintf(&text, "const ShimABI_%s_Size = unsafe.Sizeof(%s{})\nconst ShimABI_%s_Align = unsafe.Alignof(%s{})\n", root, root, root, root)
			fields(&text, root, root, root+"{}", "0", d, nested)
		}
		formatted, err := format.Source(text.Bytes())
		if err != nil {
			panic(err)
		}
		path := filepath.Join(outdir, g.name+"_overlay.go")
		if err := os.WriteFile(path, formatted, 0600); err != nil {
			panic(err)
		}
		overlay[filepath.Join(repo, g.pkg, "zz_shim_abi_generated.go")] = path
	}
	data, err := json.MarshalIndent(map[string]any{"Replace": overlay}, "", "  ")
	if err != nil {
		panic(err)
	}
	if err := os.WriteFile(filepath.Join(outdir, "overlay.json"), data, 0600); err != nil {
		panic(err)
	}
}
