package main

import (
	"go/ast"
	"go/parser"
	"go/token"
	"go/types"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func typeCheckPackages(t *testing.T, sources map[string]string, order []string) []*types.Package {
	t.Helper()
	fset := token.NewFileSet()
	pkgs := make(map[string]*types.Package, len(sources))
	imp := importerFunc(func(path string) (*types.Package, error) {
		if p, ok := pkgs[path]; ok {
			return p, nil
		}
		return nil, os.ErrNotExist
	})
	var result []*types.Package
	for _, impPath := range order {
		f, err := parser.ParseFile(fset, impPath+".go", sources[impPath], 0)
		if err != nil {
			t.Fatalf("parse %s: %v", impPath, err)
		}
		cfg := types.Config{Importer: imp}
		pkg, err := cfg.Check(impPath, fset, []*ast.File{f}, nil)
		if err != nil {
			t.Fatalf("typecheck %s: %v", impPath, err)
		}
		pkgs[impPath] = pkg
		result = append(result, pkg)
	}
	return result
}

type importerFunc func(path string) (*types.Package, error)

func (f importerFunc) Import(path string) (*types.Package, error) { return f(path) }

func TestEmitKotlinAsyncGeneratesClientAndSuspendProxy(t *testing.T) {
	sources := map[string]string{
		"example.com/goasync": `package goasync
type CancelHandle interface { Cancel() }
type VoidCompletion interface { Resolve(); Reject(msg string, canceled bool) }
type BytesCompletion interface { Resolve(value []byte); Reject(msg string, canceled bool) }
type Int64Completion interface { Resolve(value int64); Reject(msg string, canceled bool) }
`,
		"example.com/demo": `package demo
import "example.com/goasync"

type DemoCompletion interface {
	Resolve(value *Demo)
	Reject(msg string, canceled bool)
}

type Demo struct{}

func BootAsync(id string, data []byte, cb DemoCompletion) goasync.CancelHandle { return nil }
func (d *Demo) FetchAsync(in string, cb goasync.BytesCompletion) goasync.CancelHandle { return nil }
func (d *Demo) CloseAsync(cb goasync.VoidCompletion) goasync.CancelHandle { return nil }
func (d *Demo) SyncID() string { return "" }

type BaseHost interface {
	ID() string
	OpenFD(name string) (int32, error)
}

type Host interface {
	BaseHost
	CreateAsync(id string, config []byte, cb goasync.Int64Completion) goasync.CancelHandle
	CloseAsync(cb goasync.VoidCompletion) goasync.CancelHandle
}
`,
	}

	pkgs := typeCheckPackages(t, sources, []string{"example.com/goasync", "example.com/demo"})
	outDir := t.TempDir()
	if err := emitKotlinAsync("com.example.gobind", outDir, pkgs); err != nil {
		t.Fatalf("emitKotlinAsync: %v", err)
	}

	read := func(rel string) string {
		t.Helper()
		raw, err := os.ReadFile(filepath.Join(outDir, rel))
		if err != nil {
			t.Fatalf("read %s: %v", rel, err)
		}
		return string(raw)
	}

	clientKt := read("com/example/gobind/demo/DemoAsync.kt")
	for _, want := range []string{
		"package com.example.gobind.demo",
		"import go.awaitGobind",
		"suspend fun boot(id: String, data: ByteArray): Demo_ = awaitGobind<Demo_, com.example.gobind.goasync.CancelHandle>",
		"Demo.bootAsync(id, data, _completion)",
		"suspend fun Demo_.fetch(`in`: String): ByteArray = awaitGobind<ByteArray, com.example.gobind.goasync.CancelHandle>",
		"override fun resolve(value: ByteArray?) = _cb.resolve(value ?: ByteArray(0))",
		"this.fetchAsync(`in`, _completion)",
		"suspend fun Demo_.close(): Unit = awaitGobind<Unit, com.example.gobind.goasync.CancelHandle>",
		"override fun resolve() = _cb.resolve(Unit)",
	} {
		if !strings.Contains(clientKt, want) {
			t.Fatalf("DemoAsync.kt missing %q:\n%s", want, clientKt)
		}
	}
	if strings.Contains(clientKt, "syncID") {
		t.Fatalf("DemoAsync.kt unexpectedly emitted sync method:\n%s", clientKt)
	}

	proxyKt := read("com/example/gobind/demo/SuspendHost.kt")
	for _, want := range []string{
		"import go.launchGobindProxy",
		"interface SuspendHost {",
		"suspend fun create(id: String, config: ByteArray): Long",
		"suspend fun close()",
		"fun id(): String",
		"fun openFD(name: String): Int",
		"fun SuspendHost.toGobind(scope: CoroutineScope): Host {",
		"override fun createAsync(id: String?, config: ByteArray?, _cb: com.example.gobind.goasync.Int64Completion): com.example.gobind.goasync.CancelHandle = launchGobindProxy<Long, com.example.gobind.goasync.CancelHandle>(",
		`_impl.create(id ?: "", config ?: ByteArray(0))`,
		"override fun closeAsync(_cb: com.example.gobind.goasync.VoidCompletion): com.example.gobind.goasync.CancelHandle = launchGobindProxy<Unit, com.example.gobind.goasync.CancelHandle>(",
		"override fun id(): String = _impl.id()",
		`override fun openFD(name: String?): Int = _impl.openFD(name ?: "")`,
	} {
		if !strings.Contains(proxyKt, want) {
			t.Fatalf("SuspendHost.kt missing %q:\n%s", want, proxyKt)
		}
	}

	// Regular mode must not emit GoAsync.kt or Suspend*.kt for non-async interfaces.
	for _, absent := range []string{
		"com/example/gobind/GoAsync.kt",
		"go/GoAsync.kt",
		"com/example/gobind/demo/SuspendBaseHost.kt",
		"com/example/gobind/goasync/SuspendCancelHandle.kt",
		"com/example/gobind/goasync/GoasyncAsync.kt",
	} {
		if _, err := os.Stat(filepath.Join(outDir, absent)); !os.IsNotExist(err) {
			t.Fatalf("unexpected generated file %s", absent)
		}
	}
}

func TestRenderGoAsyncRuntime(t *testing.T) {
	runtimeKt := renderGoAsyncRuntime()
	for _, want := range []string{
		"package go\n",
		"class GoException(",
		"class GobindCallback<T>(",
		"suspend fun <T, H : Any> awaitGobind(",
		"fun <T, H> launchGobindProxy(",
		"CoroutineStart.UNDISPATCHED",
	} {
		if !strings.Contains(runtimeKt, want) {
			t.Fatalf("renderGoAsyncRuntime() missing %q:\n%s", want, runtimeKt)
		}
	}
	for _, forbidden := range []string{
		"internal class",
		"internal suspend fun",
		"internal fun",
		"public class",
		"public suspend fun",
		"public fun",
	} {
		if strings.Contains(runtimeKt, forbidden) {
			t.Fatalf("renderGoAsyncRuntime() unexpectedly contains %q:\n%s", forbidden, runtimeKt)
		}
	}
}

func TestEmitKotlinAsyncNoOpWithoutAsyncMethods(t *testing.T) {
	sources := map[string]string{
		"example.com/plain": `package plain
type Box struct{}
func (b *Box) Value() int64 { return 0 }
`,
	}
	pkgs := typeCheckPackages(t, sources, []string{"example.com/plain"})
	outDir := t.TempDir()
	if err := emitKotlinAsync("com.example.gobind", outDir, pkgs); err != nil {
		t.Fatalf("emitKotlinAsync: %v", err)
	}
	entries, err := os.ReadDir(outDir)
	if err != nil {
		t.Fatalf("ReadDir: %v", err)
	}
	if len(entries) != 0 {
		t.Fatalf("expected no files for non-async package, got %v", entries)
	}
}
