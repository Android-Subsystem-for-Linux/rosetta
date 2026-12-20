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
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"os"
	"path/filepath"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/goexport"
	"golang.org/x/mobile/bind"
)

type cliConfig struct {
	runtimeOnly  bool
	srcjarOut    string
	libName      string
	javaPkg      string
	goDir        string
	javaDir      string
	proguardOut  string
	stdlibPkgDir string
	seqGoSupport string
	seqJava      string
	seqAndroidC  string
	seqAndroidGo string
	seqAndroidH  string
	exportFlags  goexport.StringList
	pkgFlags     goexport.StringList
	tagFlags     goexport.StringList
}

func main() {
	var cfg cliConfig
	flag.BoolVar(&cfg.runtimeOnly, "runtime-only", false, "emit only the shared go.* runtime srcjar and ProGuard rules")
	flag.StringVar(&cfg.srcjarOut, "srcjar", "", "output .srcjar path (used with -runtime-only)")
	flag.StringVar(&cfg.libName, "libname", "", "native shared library name passed to Seq.load")
	flag.StringVar(&cfg.javaPkg, "javapkg", "", "Java package prefix for generated classes")
	flag.StringVar(&cfg.goDir, "go-dir", "", "output directory for generated Go/C/H bridge sources")
	flag.StringVar(&cfg.javaDir, "java-dir", "", "output directory for generated Java sources")
	flag.StringVar(&cfg.proguardOut, "proguard", "", "output file path for consumer ProGuard rules")
	flag.StringVar(&cfg.stdlibPkgDir, "stdlib-pkg-dir", "", "rules_go GoStdLib pkg directory")
	flag.StringVar(&cfg.seqGoSupport, "seq-go-support", "", "path to x/mobile/bind/seq.go.support")
	flag.StringVar(&cfg.seqJava, "seq-java", "", "path to x/mobile/bind/java/Seq.java")
	flag.StringVar(&cfg.seqAndroidC, "seq-android-c", "", "path to x/mobile/bind/java/seq_android.c.support")
	flag.StringVar(&cfg.seqAndroidGo, "seq-android-go", "", "path to x/mobile/bind/java/seq_android.go.support")
	flag.StringVar(&cfg.seqAndroidH, "seq-android-h", "", "path to x/mobile/bind/java/seq_android.h")
	flag.Var(&cfg.exportFlags, "export", "importpath=path.x mapping from rules_go GoArchive")
	flag.Var(&cfg.pkgFlags, "pkg", "importpath=src1.go,src2.go,... package to bind (in order)")
	flag.Var(&cfg.tagFlags, "tag", "Go build tag to enable when matching package sources")
	flag.Parse()

	if cfg.runtimeOnly {
		if err := runRuntimeOnly(&cfg); err != nil {
			fail(err)
		}
		return
	}
	if err := runBind(&cfg); err != nil {
		fail(err)
	}
}

func runRuntimeOnly(cfg *cliConfig) error {
	if cfg.seqJava == "" || cfg.srcjarOut == "" || cfg.proguardOut == "" {
		return fmt.Errorf("-runtime-only requires -seq-java, -srcjar, and -proguard")
	}
	if cfg.javaPkg != "" || cfg.goDir != "" || cfg.javaDir != "" || cfg.libName != "" ||
		cfg.stdlibPkgDir != "" || cfg.seqGoSupport != "" || cfg.seqAndroidC != "" ||
		cfg.seqAndroidGo != "" || cfg.seqAndroidH != "" ||
		len(cfg.exportFlags) > 0 || len(cfg.pkgFlags) > 0 || len(cfg.tagFlags) > 0 {
		return fmt.Errorf("-runtime-only does not accept binding flags")
	}
	return emitRuntimeOnly(cfg.seqJava, cfg.srcjarOut, cfg.proguardOut)
}

func runBind(cfg *cliConfig) error {
	if cfg.seqJava != "" || cfg.srcjarOut != "" {
		return fmt.Errorf("-seq-java and -srcjar are only valid with -runtime-only")
	}
	if cfg.libName == "" || cfg.javaPkg == "" || cfg.goDir == "" || cfg.javaDir == "" ||
		cfg.proguardOut == "" || cfg.stdlibPkgDir == "" || cfg.seqGoSupport == "" ||
		cfg.seqAndroidC == "" || cfg.seqAndroidGo == "" || cfg.seqAndroidH == "" {
		return fmt.Errorf("missing required binding, output, stdlib, or seq support flags")
	}
	if len(cfg.pkgFlags) == 0 {
		return fmt.Errorf("at least one -pkg must be specified")
	}

	fset := token.NewFileSet()
	imp, err := goexport.NewImporter(fset, cfg.exportFlags, cfg.stdlibPkgDir)
	if err != nil {
		return err
	}

	typePkgs, astPkgs, err := loadBoundPackages(fset, imp, cfg.pkgFlags, cfg.tagFlags)
	if err != nil {
		return err
	}

	for i, pkg := range typePkgs {
		if err := emitPackage(fset, cfg.javaPkg, cfg.libName, cfg.goDir, cfg.javaDir, pkg, astPkgs[i], typePkgs); err != nil {
			return err
		}
	}
	if err := emitPackage(fset, cfg.javaPkg, cfg.libName, cfg.goDir, cfg.javaDir, nil, nil, typePkgs); err != nil {
		return err
	}
	if err := emitKotlinAsync(cfg.javaPkg, cfg.javaDir, typePkgs); err != nil {
		return err
	}

	if err := writeFile(filepath.Join(cfg.goDir, "seq.h"), func(w io.Writer) error {
		return genPkgH(w, "seq")
	}); err != nil {
		return err
	}
	copies := [][2]string{
		{cfg.seqGoSupport, filepath.Join(cfg.goDir, "seq.go")},
		{cfg.seqAndroidC, filepath.Join(cfg.goDir, "seq_android.c")},
		{cfg.seqAndroidGo, filepath.Join(cfg.goDir, "seq_android.go")},
		{cfg.seqAndroidH, filepath.Join(cfg.goDir, "seq_android.h")},
	}
	for _, pair := range copies {
		if err := copyFile(pair[0], pair[1]); err != nil {
			return err
		}
	}

	proguard := fmt.Sprintf("-keep class %s.** { *; }\n", cfg.javaPkg)
	return writeBytes(cfg.proguardOut, []byte(proguard))
}

func loadBoundPackages(
	fset *token.FileSet,
	imp types.Importer,
	pkgFlags, tagFlags []string,
) ([]*types.Package, [][]*ast.File, error) {
	buildCtx := build.Default
	buildCtx.GOOS = "android"
	buildCtx.GOARCH = "arm64"
	buildCtx.CgoEnabled = true
	buildCtx.BuildTags = append([]string(nil), tagFlags...)

	typePkgs := make([]*types.Package, 0, len(pkgFlags))
	astPkgs := make([][]*ast.File, 0, len(pkgFlags))
	for _, entry := range pkgFlags {
		impPath, rawSrcs, ok := strings.Cut(entry, "=")
		if !ok || impPath == "" {
			return nil, nil, fmt.Errorf("invalid -pkg %q", entry)
		}
		pkg, err := imp.Import(impPath)
		if err != nil {
			return nil, nil, fmt.Errorf("import %s: %w", impPath, err)
		}
		var astFiles []*ast.File
		if rawSrcs != "" {
			for _, src := range strings.Split(rawSrcs, ",") {
				if src == "" || !strings.HasSuffix(src, ".go") || strings.HasSuffix(src, "_test.go") {
					continue
				}
				matched, err := buildCtx.MatchFile(filepath.Dir(src), filepath.Base(src))
				if err != nil {
					return nil, nil, fmt.Errorf("match %s: %w", src, err)
				}
				if !matched {
					continue
				}
				f, err := parser.ParseFile(fset, src, nil, parser.ParseComments)
				if err != nil {
					return nil, nil, fmt.Errorf("parse %s: %w", src, err)
				}
				astFiles = append(astFiles, f)
			}
		}
		typePkgs = append(typePkgs, pkg)
		astPkgs = append(astPkgs, astFiles)
	}
	return typePkgs, astPkgs, nil
}

func fail(err error) {
	fmt.Fprintln(os.Stderr, "gobind-bazel:", err)
	os.Exit(1)
}

func emitPackage(
	fset *token.FileSet,
	javaPkg, libName, goDir, javaDir string,
	p *types.Package,
	astFiles []*ast.File,
	allPkg []*types.Package,
) error {
	pname := "universe"
	goFile := "go_main.go"
	javaFile := ""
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
		return genPkgH(w, pname)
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

	if p != nil {
		pkgDir := strings.ReplaceAll(bind.JavaPkgName(javaPkg, p), ".", string(filepath.Separator))
		buf.Reset()
		if err := g.GenJava(); err != nil {
			return fmt.Errorf("GenJava %s: %w", pname, err)
		}
		rewritten, err := rewriteFacadeJava(buf.String(), libName)
		if err != nil {
			return fmt.Errorf("rewrite %s: %w", javaFile, err)
		}
		if err := writeBytes(filepath.Join(javaDir, pkgDir, javaFile), []byte(rewritten)); err != nil {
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

func genPkgH(w io.Writer, pname string) error {
	_, err := fmt.Fprintf(w, `// Code generated by gobind. DO NOT EDIT.

#ifdef __GOBIND_ANDROID__
#include "%[1]s_android.h"
#endif
#ifdef __GOBIND_DARWIN__
#include "%[1]s_darwin.h"
#endif`, pname)
	return err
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
