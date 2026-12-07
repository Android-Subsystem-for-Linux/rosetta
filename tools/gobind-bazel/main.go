// Command gobind-bazel generates Go/C/H JNI bridges, Java stubs, and consumer
// ProGuard rules from compiled rules_go GoArchive .x export files without
// invoking `go list` or `gomobile`.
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
	"os"
	"path/filepath"
	"strings"
	"unicode"
	"unicode/utf8"

	"golang.org/x/mobile/bind"
)

type stringList []string

func (s *stringList) String() string { return strings.Join(*s, ",") }
func (s *stringList) Set(v string) error {
	*s = append(*s, v)
	return nil
}

func main() {
	javaPkg := flag.String("javapkg", "", "Java package prefix for generated classes")
	goDir := flag.String("go-dir", "", "output directory for generated Go/C/H bridge sources")
	javaDir := flag.String("java-dir", "", "output directory for generated Java sources")
	proguardOut := flag.String("proguard", "", "output file path for consumer ProGuard rules")
	stdlibPkgDir := flag.String("stdlib-pkg-dir", "", "rules_go GoStdLib pkg directory")
	seqGoSupport := flag.String("seq-go-support", "", "path to x/mobile/bind/seq.go.support")
	seqJava := flag.String("seq-java", "", "path to x/mobile/bind/java/Seq.java")
	seqAndroidC := flag.String("seq-android-c", "", "path to x/mobile/bind/java/seq_android.c.support")
	seqAndroidGo := flag.String("seq-android-go", "", "path to x/mobile/bind/java/seq_android.go.support")
	seqAndroidH := flag.String("seq-android-h", "", "path to x/mobile/bind/java/seq_android.h")
	var exportFlags stringList
	var pkgFlags stringList
	flag.Var(&exportFlags, "export", "importpath=path.x mapping from rules_go GoArchive")
	flag.Var(&pkgFlags, "pkg", "importpath=src1.go,src2.go,... package to bind (in order)")
	flag.Parse()

	if *javaPkg == "" || *goDir == "" || *javaDir == "" || *proguardOut == "" || *stdlibPkgDir == "" {
		fail(fmt.Errorf("missing required output or stdlib flags"))
	}
	if len(pkgFlags) == 0 {
		fail(fmt.Errorf("at least one -pkg must be specified"))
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

	fset := token.NewFileSet()
	lookup := func(impPath string) (io.ReadCloser, error) {
		if f, ok := exports[impPath]; ok {
			return os.Open(f)
		}
		if f, ok := stdlibArchives[impPath]; ok {
			return os.Open(f)
		}
		return nil, fmt.Errorf("no export archive for %s", impPath)
	}
	imp := importer.ForCompiler(fset, "gc", lookup)

	buildCtx := build.Default
	buildCtx.GOOS = "android"
	buildCtx.GOARCH = "arm64"
	buildCtx.CgoEnabled = true
	buildCtx.BuildTags = []string{"rosetta_mobile_assets"}

	typePkgs := make([]*types.Package, 0, len(pkgFlags))
	astPkgs := make([][]*ast.File, 0, len(pkgFlags))
	for _, entry := range pkgFlags {
		impPath, rawSrcs, ok := strings.Cut(entry, "=")
		if !ok || impPath == "" {
			fail(fmt.Errorf("invalid -pkg %q", entry))
		}
		pkg, err := imp.Import(impPath)
		if err != nil {
			fail(fmt.Errorf("import %s: %w", impPath, err))
		}
		var astFiles []*ast.File
		if rawSrcs != "" {
			for _, src := range strings.Split(rawSrcs, ",") {
				if src == "" || !strings.HasSuffix(src, ".go") || strings.HasSuffix(src, "_test.go") {
					continue
				}
				matched, err := buildCtx.MatchFile(filepath.Dir(src), filepath.Base(src))
				if err != nil {
					fail(fmt.Errorf("match %s: %w", src, err))
				}
				if !matched {
					continue
				}
				f, err := parser.ParseFile(fset, src, nil, parser.ParseComments)
				if err != nil {
					fail(fmt.Errorf("parse %s: %w", src, err))
				}
				astFiles = append(astFiles, f)
			}
		}
		typePkgs = append(typePkgs, pkg)
		astPkgs = append(astPkgs, astFiles)
	}

	for i, pkg := range typePkgs {
		if err := emitPackage(fset, *javaPkg, *goDir, *javaDir, pkg, astPkgs[i], typePkgs); err != nil {
			fail(err)
		}
	}
	if err := emitPackage(fset, *javaPkg, *goDir, *javaDir, nil, nil, typePkgs); err != nil {
		fail(err)
	}
	if err := emitKotlinAsync(*javaPkg, *javaDir, typePkgs); err != nil {
		fail(err)
	}

	if err := writeFile(filepath.Join(*goDir, "seq.h"), func(w io.Writer) error {
		genPkgH(w, "seq")
		return nil
	}); err != nil {
		fail(err)
	}
	copies := [][2]string{
		{*seqGoSupport, filepath.Join(*goDir, "seq.go")},
		{*seqAndroidC, filepath.Join(*goDir, "seq_android.c")},
		{*seqAndroidGo, filepath.Join(*goDir, "seq_android.go")},
		{*seqAndroidH, filepath.Join(*goDir, "seq_android.h")},
		{*seqJava, filepath.Join(*javaDir, "go", "Seq.java")},
	}
	for _, pair := range copies {
		if err := copyFile(pair[0], pair[1]); err != nil {
			fail(err)
		}
	}

	proguard := fmt.Sprintf("-keep class go.** { *; }\n-keep class %s.** { *; }\n", *javaPkg)
	if err := os.MkdirAll(filepath.Dir(*proguardOut), 0o755); err != nil {
		fail(err)
	}
	if err := os.WriteFile(*proguardOut, []byte(proguard), 0o644); err != nil {
		fail(err)
	}
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "gobind-bazel:", err)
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

func emitPackage(
	fset *token.FileSet,
	javaPkg, goDir, javaDir string,
	p *types.Package,
	astFiles []*ast.File,
	allPkg []*types.Package,
) error {
	pname := "universe"
	goFile := "go_main.go"
	javaFile := "Universe.java"
	if p != nil {
		pname = p.Name()
		goFile = "go_" + pname + "main.go"
		r, size := utf8.DecodeRuneInString(pname)
		javaFile = string(unicode.ToUpper(r)) + pname[size:] + ".java"
	}

	if err := writeFile(filepath.Join(goDir, goFile), func(w io.Writer) error {
		return bind.GenGo(&bind.GeneratorConfig{
			Writer: w,
			Fset:   fset,
			Pkg:    p,
			AllPkg: allPkg,
		})
	}); err != nil {
		return fmt.Errorf("GenGo %s: %w", pname, err)
	}

	if err := writeFile(filepath.Join(goDir, pname+".h"), func(w io.Writer) error {
		genPkgH(w, pname)
		return nil
	}); err != nil {
		return err
	}

	var buf bytes.Buffer
	g := &bind.JavaGen{
		JavaPkg: javaPkg,
		Generator: &bind.Generator{
			Printer: &bind.Printer{Buf: &buf, IndentEach: []byte("\t")},
			Fset:    fset,
			AllPkg:  allPkg,
			Pkg:     p,
			Files:   astFiles,
		},
	}
	g.Init(nil)

	pkgDir := strings.ReplaceAll(bind.JavaPkgName(javaPkg, p), ".", string(filepath.Separator))
	buf.Reset()
	if err := g.GenJava(); err != nil {
		return fmt.Errorf("GenJava %s: %w", pname, err)
	}
	if err := writeBytes(filepath.Join(javaDir, pkgDir, javaFile), buf.Bytes()); err != nil {
		return err
	}
	for i, name := range g.ClassNames() {
		buf.Reset()
		if err := g.GenClass(i); err != nil {
			return fmt.Errorf("GenClass %s.%s: %w", pname, name, err)
		}
		if err := writeBytes(filepath.Join(javaDir, pkgDir, name+".java"), buf.Bytes()); err != nil {
			return err
		}
	}

	buf.Reset()
	if err := g.GenC(); err != nil {
		return fmt.Errorf("GenC %s: %w", pname, err)
	}
	if err := writeBytes(filepath.Join(goDir, pname+"_android.c"), buf.Bytes()); err != nil {
		return err
	}

	buf.Reset()
	if err := g.GenH(); err != nil {
		return fmt.Errorf("GenH %s: %w", pname, err)
	}
	return writeBytes(filepath.Join(goDir, pname+"_android.h"), buf.Bytes())
}

func genPkgH(w io.Writer, pname string) {
	fmt.Fprintf(w, `// Code generated by gobind. DO NOT EDIT.

#ifdef __GOBIND_ANDROID__
#include "%[1]s_android.h"
#endif
#ifdef __GOBIND_DARWIN__
#include "%[1]s_darwin.h"
#endif`, pname)
}

func writeFile(dst string, fn func(io.Writer) error) error {
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	f, err := os.Create(dst)
	if err != nil {
		return err
	}
	if err := fn(f); err != nil {
		_ = f.Close()
		return err
	}
	return f.Close()
}

func writeBytes(dst string, data []byte) error {
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	return os.WriteFile(dst, data, 0o644)
}

func copyFile(src, dst string) error {
	data, err := os.ReadFile(src)
	if err != nil {
		return fmt.Errorf("read %s: %w", src, err)
	}
	return writeBytes(dst, data)
}
