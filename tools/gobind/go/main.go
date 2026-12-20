// Command extract analyzes Go packages annotated with //gobind:* directives
// from compiled rules_go .x export archives and emits a deterministic Protobuf
// IR and Go/C JNA ABI bridge sources.
package main

import (
	"flag"
	"fmt"
	"go/ast"
	"go/build"
	"go/parser"
	"go/token"
	"go/types"
	"os"
	"path/filepath"
	"runtime"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/goexport"
)

type cliConfig struct {
	irOut          string
	goDir          string
	libName        string
	kotlinPackage  string
	runtimePackage string
	rtGoPkg        string
	goos           string
	goarch         string
	stdlibPkgDir   string
	initPkgs       goexport.StringList
	exportFlags    goexport.StringList
	pkgFlags       goexport.StringList
	tagFlags       goexport.StringList
}

func main() {
	var cfg cliConfig
	flag.StringVar(&cfg.irOut, "ir", "", "output path for deterministic serialized gobind.ir.Module protobuf")
	flag.StringVar(&cfg.goDir, "go-dir", "", "optional output directory for generated Go/C bridge sources")
	flag.StringVar(&cfg.libName, "libname", "", "native shared library name loaded by GoRuntime")
	flag.StringVar(&cfg.kotlinPackage, "ktpkg", "", "base Kotlin package for generated bindings")
	flag.StringVar(&cfg.runtimePackage, "rtpkg", "", "Kotlin package containing shared GoRuntime")
	flag.StringVar(&cfg.rtGoPkg, "rt-go-pkg", "", "Go import path of shared gobind runtime package")
	flag.StringVar(&cfg.goos, "goos", runtime.GOOS, "target GOOS for build-tag matching")
	flag.StringVar(&cfg.goarch, "goarch", runtime.GOARCH, "target GOARCH for build-tag matching")
	flag.StringVar(&cfg.stdlibPkgDir, "stdlib-pkg-dir", "", "rules_go GoStdLib pkg directory")
	flag.Var(&cfg.initPkgs, "init-pkg", "additional Go import path blank-imported in generated package main")
	flag.Var(&cfg.exportFlags, "export", "importpath=path.x mapping from rules_go GoArchive")
	flag.Var(&cfg.pkgFlags, "pkg", "importpath=src1.go,src2.go,... package to bind")
	flag.Var(&cfg.tagFlags, "tag", "Go build tag to enable when matching package sources")
	flag.Parse()

	if err := run(&cfg); err != nil {
		fmt.Fprintln(os.Stderr, "gobind-extract:", err)
		os.Exit(1)
	}
}

func run(cfg *cliConfig) error {
	if cfg.irOut == "" || cfg.libName == "" || cfg.kotlinPackage == "" || cfg.runtimePackage == "" || cfg.stdlibPkgDir == "" {
		return fmt.Errorf("-ir, -libname, -ktpkg, -rtpkg, and -stdlib-pkg-dir are required")
	}
	if cfg.goDir != "" && cfg.rtGoPkg == "" {
		return fmt.Errorf("-rt-go-pkg is required when -go-dir is set")
	}
	if len(cfg.pkgFlags) == 0 {
		return fmt.Errorf("at least one -pkg must be specified")
	}

	fset := token.NewFileSet()
	imp, err := goexport.NewImporter(fset, cfg.exportFlags, cfg.stdlibPkgDir)
	if err != nil {
		return err
	}

	inputs, err := loadPackages(fset, imp, cfg)
	if err != nil {
		return err
	}

	mod, err := analyzeModule(fset, analyzeConfig{
		libName:        cfg.libName,
		kotlinPackage:  cfg.kotlinPackage,
		runtimePackage: cfg.runtimePackage,
	}, inputs)
	if err != nil {
		return err
	}

	raw, err := marshalDeterministicIR(mod)
	if err != nil {
		return fmt.Errorf("marshal IR: %w", err)
	}
	if err := writeBytes(cfg.irOut, raw); err != nil {
		return err
	}
	if cfg.goDir != "" {
		if err := emitGoBridge(cfg.goDir, mod, cfg.rtGoPkg, cfg.initPkgs); err != nil {
			return fmt.Errorf("emit Go bridge: %w", err)
		}
	}
	return nil
}

func loadPackages(fset *token.FileSet, imp types.Importer, cfg *cliConfig) ([]packageInput, error) {
	buildCtx := build.Default
	buildCtx.GOOS = cfg.goos
	buildCtx.GOARCH = cfg.goarch
	buildCtx.CgoEnabled = true
	buildCtx.BuildTags = append([]string(nil), cfg.tagFlags...)

	inputs := make([]packageInput, 0, len(cfg.pkgFlags))
	for _, entry := range cfg.pkgFlags {
		impPath, rawSrcs, ok := strings.Cut(entry, "=")
		if !ok || impPath == "" {
			return nil, fmt.Errorf("invalid -pkg %q", entry)
		}
		pkg, err := imp.Import(impPath)
		if err != nil {
			return nil, fmt.Errorf("import %s: %w", impPath, err)
		}
		var astFiles []*ast.File
		if rawSrcs != "" {
			for _, src := range strings.Split(rawSrcs, ",") {
				if src == "" || !strings.HasSuffix(src, ".go") || strings.HasSuffix(src, "_test.go") {
					continue
				}
				matched, err := buildCtx.MatchFile(filepath.Dir(src), filepath.Base(src))
				if err != nil {
					return nil, fmt.Errorf("match %s: %w", src, err)
				}
				if !matched {
					continue
				}
				f, err := parser.ParseFile(fset, src, nil, parser.ParseComments)
				if err != nil {
					return nil, fmt.Errorf("parse %s: %w", src, err)
				}
				astFiles = append(astFiles, f)
			}
		}
		inputs = append(inputs, packageInput{pkg: pkg, files: astFiles})
	}
	return inputs, nil
}

func writeBytes(dst string, data []byte) error {
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	return os.WriteFile(dst, data, 0o644)
}
