// Command stateify generates gVisor save/restore code for out-of-tree Sentry
// packages inside Bazel without invoking `go list`, `go tool`, or `go env`.
//
// Usage:
//
//	stateify -stateify PATH -fullpkg PKG -output OUT -- SRC.go...
package main

import (
	"bytes"
	"flag"
	"fmt"
	"go/ast"
	"go/build"
	"go/format"
	"go/parser"
	"go/printer"
	"go/token"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
)

const statePackage = "gvisor.dev/gvisor/pkg/state"

func main() {
	stateifyBin := flag.String("stateify", "", "path to go_stateify binary")
	fullPkg := flag.String("fullpkg", "", "full Go package path for type registration")
	outputPath := flag.String("output", "", "output *_state_autogen.go file path")
	flag.Parse()

	if *stateifyBin == "" || *fullPkg == "" || *outputPath == "" || flag.NArg() == 0 {
		fail(fmt.Errorf("usage: stateify -stateify BIN -fullpkg PKG -output OUT -- <srcs>"))
	}
	if err := generate(*stateifyBin, *fullPkg, *outputPath, flag.Args()); err != nil {
		fail(err)
	}
}

func isAllDigits(s string) bool {
	for i := range len(s) {
		if s[i] < '0' || s[i] > '9' {
			return false
		}
	}
	return len(s) > 0
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "stateify:", err)
	os.Exit(1)
}

func generate(stateifyBin, fullPkg, outputPath string, inputs []string) error {
	absBin, err := filepath.Abs(stateifyBin)
	if err != nil {
		return err
	}
	tmpDir, err := os.MkdirTemp("", "stateify-*")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(tmpDir) }()

	// Match the product target constraints (android/arm64, cgo enabled) so files
	// such as *_other.go do not poison the ANDed build constraint header.
	ctx := build.Default
	ctx.GOOS = "android"
	ctx.GOARCH = "arm64"
	ctx.CgoEnabled = true
	ctx.UseAllFiles = false

	var matched []string
	for _, src := range inputs {
		base := filepath.Base(src)
		if !strings.HasSuffix(base, ".go") || strings.HasSuffix(base, "_test.go") || strings.Contains(base, "_autogen") {
			continue
		}
		ok, err := ctx.MatchFile(filepath.Dir(src), base)
		if err != nil {
			return fmt.Errorf("match %s: %w", src, err)
		}
		if !ok {
			continue
		}
		absSrc, err := filepath.Abs(src)
		if err != nil {
			return err
		}
		if err := os.Symlink(absSrc, filepath.Join(tmpDir, base)); err != nil {
			return err
		}
		matched = append(matched, base)
	}
	sort.Strings(matched)
	if len(matched) == 0 {
		return fmt.Errorf("no matching Go sources for %s", fullPkg)
	}

	tmpOut := filepath.Join(tmpDir, filepath.Base(outputPath))
	args := []string{
		"-fullpkg=" + fullPkg,
		"-statepkg=" + statePackage,
		"-output=" + tmpOut,
		"--",
	}
	args = append(args, matched...)
	cmd := exec.Command(absBin, args...)
	cmd.Dir = tmpDir
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("go_stateify %s: %w\n%s", fullPkg, err, stderr.Bytes())
	}

	raw, err := os.ReadFile(tmpOut)
	if err != nil {
		return err
	}
	formatted, err := pruneAndFormatImports(outputPath, raw)
	if err != nil {
		return fmt.Errorf("format %s: %w", fullPkg, err)
	}
	if err := os.MkdirAll(filepath.Dir(outputPath), 0o755); err != nil {
		return err
	}
	return os.WriteFile(outputPath, formatted, 0o644)
}

// pruneAndFormatImports removes unused imports emitted by go_stateify and
// ensures "context" is imported if referenced, without invoking external `go`.
func pruneAndFormatImports(filename string, src []byte) ([]byte, error) {
	fset := token.NewFileSet()
	file, err := parser.ParseFile(fset, filename, src, parser.ParseComments)
	if err != nil {
		return nil, err
	}

	used := map[string]bool{}
	ast.Inspect(file, func(n ast.Node) bool {
		sel, ok := n.(*ast.SelectorExpr)
		if !ok {
			return true
		}
		if id, ok := sel.X.(*ast.Ident); ok {
			used[id.Name] = true
		}
		return true
	})

	hasContext := false
	var keptDecls []ast.Decl
	for _, decl := range file.Decls {
		gd, ok := decl.(*ast.GenDecl)
		if !ok || gd.Tok != token.IMPORT {
			keptDecls = append(keptDecls, decl)
			continue
		}
		var keptSpecs []ast.Spec
		for _, spec := range gd.Specs {
			imp := spec.(*ast.ImportSpec)
			impPath, err := strconv.Unquote(imp.Path.Value)
			if err != nil {
				return nil, err
			}
			local := path.Base(impPath)
			if imp.Name != nil {
				local = imp.Name.Name
			} else if len(local) >= 2 && local[0] == 'v' && isAllDigits(local[1:]) {
				local = path.Base(path.Dir(impPath))
			}
			if local == "_" || local == "." || !token.IsIdentifier(local) || token.IsKeyword(local) || used[local] {
				if local == "context" {
					hasContext = true
				}
				keptSpecs = append(keptSpecs, imp)
			}
		}
		if len(keptSpecs) > 0 {
			gd.Specs = keptSpecs
			keptDecls = append(keptDecls, gd)
		}
	}
	if used["context"] && !hasContext {
		ctxSpec := &ast.ImportSpec{Path: &ast.BasicLit{Kind: token.STRING, Value: `"context"`}}
		inserted := false
		for _, decl := range keptDecls {
			if gd, ok := decl.(*ast.GenDecl); ok && gd.Tok == token.IMPORT {
				gd.Specs = append([]ast.Spec{ctxSpec}, gd.Specs...)
				inserted = true
				break
			}
		}
		if !inserted {
			keptDecls = append([]ast.Decl{&ast.GenDecl{Tok: token.IMPORT, Specs: []ast.Spec{ctxSpec}}}, keptDecls...)
		}
	}
	file.Decls = keptDecls

	var buf bytes.Buffer
	if err := printer.Fprint(&buf, fset, file); err != nil {
		return nil, err
	}
	return format.Source(buf.Bytes())
}
