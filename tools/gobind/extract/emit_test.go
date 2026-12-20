package main

import (
	"bytes"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"path"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
)

func TestEmitGoBridgeRichModule(t *testing.T) {
	proxySrc := `package proxy

import "context"

//gobind:export
type Base interface {
	Ping() int32
}

//gobind:export
type Left interface {
	Base
	LeftOp()
}

//gobind:export
type Right interface {
	Base
	RightOp()
}

//gobind:export
type Diamond interface {
	Left
	Right
}

//gobind:export
type AssetFiles interface {
	OpenAssetFD(ctx context.Context, name string) (int64, error)
}

//gobind:export
type SpawnedExecutor interface {
	ID() int64
	Tag() string
	Raw() []byte
	WaitExit(ctx context.Context) (int64, error)
}

//gobind:export
type ProcessHost interface {
	SpawnExecutor(ctx context.Context, nativeThreads int64) (SpawnedExecutor, error)
	ContainerExited(exitCode int64)
}

//gobind:export
type SentryHostProxy interface {
	ProcessHost
	AssetFiles
}
`
	engineSrc := `package engine

import (
	"context"

	"example.com/proxy"
)

//gobind:record
type Empty struct{}

//gobind:record
type StreamDescriptors struct {
	MemoryFD  int32
	ControlFD int32
}

//gobind:record
type NestedRecord struct {
	Stream StreamDescriptors
	Tag    string
	Data   []byte
	Flags  uint32
	Mask   uint64
	Ratio  float32
	Weight float64
	Active bool
}

//gobind:export
type ExecSessionListener interface {
	OnExit(exitCode int64)
	Notify(ctx context.Context, msg string) error
}

//gobind:export
type Bidi interface {
	Echo(s string) string
}

//gobind:export
type Host interface {
	Exec(ctx context.Context, cmd string, listener ExecSessionListener) (proxy.SpawnedExecutor, error)
	EchoHandle(ctx context.Context, d *Daemon) (*Daemon, error)
	SyncHandle(d *Daemon) (*Daemon, error)
	SyncRecord(r NestedRecord) (NestedRecord, error)
	AsyncBytes(ctx context.Context, b []byte) ([]byte, error)
	SyncNoErrHandle() *Daemon
	SyncScalars(b bool, u32 uint32, u64 uint64, f32 float32, f64 float64) (float32, error)
	SyncFlag() bool
	SyncFloat64() float64
}

//gobind:object
type Daemon struct{}

//gobind:export
func Start(ctx context.Context, host Host, sp proxy.SentryHostProxy, dia proxy.Diamond, bidi Bidi) (*Daemon, error) {
	return &Daemon{}, nil
}

//gobind:export
func ReturnBidi() Bidi { return nil }

//gobind:export
func SyncAllScalars(b bool, i32 int32, u32 uint32, i64 int64, u64 uint64, f32 float32, f64 float64) (float64, error) {
	return f64, nil
}

//gobind:export
func SyncString(s string) string { return s }

//gobind:export
func SyncBytes(b []byte) []byte { return b }

//gobind:export
func AsyncString(ctx context.Context, s string) (string, error) { return s, nil }

//gobind:export
func AsyncBytes(ctx context.Context, b []byte) ([]byte, error) { return b, nil }

//gobind:export
func RoundTripEmpty(e Empty) Empty { return e }

//gobind:direct buf
func (d *Daemon) WriteMixed(os string, buf []byte, off uint64, extra []byte) (int32, error) {
	return 0, nil
}

func (d *Daemon) Describe() NestedRecord { return NestedRecord{} }

func (d *Daemon) Stop(ctx context.Context) error { return nil }
`

	fset, inputs, imp := typeCheckPackagesWithImporter(t, []testPkgSpec{
		{importPath: "example.com/proxy", files: map[string]string{"proxy.go": proxySrc}},
		{importPath: "example.com/engine", files: map[string]string{"engine.go": engineSrc}},
	})
	mod, err := analyzeModule(fset, analyzeConfig{
		libName:        "sample",
		kotlinPackage:  "com.example.gobind",
		runtimePackage: "com.example.runtime",
	}, inputs)
	if err != nil {
		t.Fatalf("analyzeModule failed: %v", err)
	}

	outDir := t.TempDir()
	initPkgs := []string{"example.com/z_init", "example.com/a_init", "example.com/a_init"}
	if err := emitGoBridge(outDir, mod, initPkgs); err != nil {
		t.Fatalf("emitGoBridge failed: %v", err)
	}

	files := readEmittedFiles(t, outDir)
	typeCheckEmittedBridge(t, fset, imp, initPkgs, files)
	for name, content := range files {
		if strings.Contains(content, "jni.h") || strings.Contains(content, "JNI") {
			t.Errorf("%s must not reference JNI", name)
		}
	}

	// Verify gobind_main.go: sorted, deduplicated blank imports.
	mainFile := parseAndCheckImports(t, "gobind_main.go", files["gobind_main.go"])
	if len(mainFile.Imports) != 2 {
		t.Fatalf("gobind_main.go imports = %d, want 2", len(mainFile.Imports))
	}
	wantMain := []string{`"example.com/a_init"`, `"example.com/z_init"`}
	for i, imp := range mainFile.Imports {
		if imp.Path.Value != wantMain[i] || imp.Name == nil || imp.Name.Name != "_" {
			t.Errorf("gobind_main.go import[%d] = %v %s, want _ %s", i, imp.Name, imp.Path.Value, wantMain[i])
		}
	}

	// Verify gobind_abi.h contains all required typedefs & inline forwarders.
	hdr := files["gobind_abi.h"]
	for _, sym := range []string{
		"gobind_go_done_fn",
		"gobind_cancel_kt_fn",
		"gobind_drop_kt_fn",
		"gobind_invoke_kt_sync_fn",
		"gobind_invoke_kt_async_fn",
		"gobind_int64_to_ptr",
		"gobind_ptr_to_int64",
		"gobind_call_go_done",
		"gobind_call_cancel_kt",
		"gobind_call_drop_kt",
		"gobind_call_invoke_kt_sync",
		"gobind_call_invoke_kt_async",
	} {
		if !strings.Contains(hdr, sym) {
			t.Errorf("gobind_abi.h missing %q", sym)
		}
	}

	// Verify gobind_runtime.go parses, has zero unused imports, valid cgo preamble, and all 7 exports.
	rtSrc := files["gobind_runtime.go"]
	parseAndCheckImports(t, "gobind_runtime.go", rtSrc)
	assertCgoIncludeOnly(t, "gobind_runtime.go", rtSrc)
	for _, want := range []string{
		"//export gobind_init_callbacks",
		"//export gobind_free",
		"//export gobind_alloc",
		"//export gobind_release_handle",
		"//export gobind_clone_handle",
		"//export gobind_cancel_go_call",
		"//export gobind_complete_kotlin_call",
		"recover()",
		"unsafe.Slice((*byte)(ptr), int(n))",
	} {
		if !strings.Contains(rtSrc, want) {
			t.Errorf("gobind_runtime.go missing %q", want)
		}
	}

	// Verify gobind_bridge.go parses, has zero unused imports, valid cgo preamble, and key invariants.
	brSrc := files["gobind_bridge.go"]
	parseAndCheckImports(t, "gobind_bridge.go", brSrc)
	assertCgoIncludeOnly(t, "gobind_bridge.go", brSrc)
	for _, want := range []string{
		"defer gobindRecoverOut(_out3)",
		"recover()",
		"runtime.AddCleanup",
		"runtime.KeepAlive",
		"gobindDirectSlice(",
		"gobindTakeHandle(",
		"\"nil handle returned\"",
		"\"nil interface handle\"",
		"errors.Is(_callErr, context.Canceled) || errors.Is(_ctx.Err(), context.Canceled)",
		"gobindWriteOutBytes(_out3, gobindStatusOK, []byte(_res))",
		"gobindWriteOutBytes(_out3, gobindStatusOK, _res)",
		"return string(_data)",
		"return gobindNonNilBytes(_data)",
		"_w.writeString(_res)",
		"_w.writeBytes(_res)",
		"_r.readString()",
		"_r.readBytes()",
	} {
		if !strings.Contains(brSrc, want) {
			t.Errorf("gobind_bridge.go missing %q", want)
		}
	}

	// Verify mixed (wire, direct, scalar, wire) C signature order and positional param naming.
	writeMixedID := findMethodID(t, mod, "engine", "Daemon", "WriteMixed")
	wantSig := fmt.Sprintf(
		"func gobind_m%d(_handle C.int64_t, _p1Ptr unsafe.Pointer, _p1Len C.int32_t, _p2 C.int64_t, _argsPtr unsafe.Pointer, _argsLen C.int32_t, _out3 *C.int64_t)",
		writeMixedID,
	)
	if !strings.Contains(brSrc, wantSig) {
		t.Errorf("missing expected WriteMixed signature %q", wantSig)
	}
	if strings.Contains(brSrc, " os ") || strings.Contains(brSrc, "(os ") {
		t.Errorf("gobind_bridge.go leaked Go parameter name 'os'")
	}

	// Verify flattened SentryHostProxy proxy uses owning interfaces' method IDs.
	openAssetID := findIfaceMethodID(t, mod, "proxy", "AssetFiles", "OpenAssetFD")
	spawnExecID := findIfaceMethodID(t, mod, "proxy", "ProcessHost", "SpawnExecutor")
	contExitID := findIfaceMethodID(t, mod, "proxy", "ProcessHost", "ContainerExited")
	for _, want := range []string{
		"func (_p *gobindProxy_1_SentryHostProxy) OpenAssetFD(",
		fmt.Sprintf("gobindInvokeKotlinAsync(_cbID, %d, _p.handle,", openAssetID),
		"func (_p *gobindProxy_1_SentryHostProxy) SpawnExecutor(",
		fmt.Sprintf("gobindInvokeKotlinAsync(_cbID, %d, _p.handle,", spawnExecID),
		"func (_p *gobindProxy_1_SentryHostProxy) ContainerExited(",
		fmt.Sprintf("gobindInvokeKotlinSync(%d, _p.handle,", contExitID),
	} {
		if !strings.Contains(brSrc, want) {
			t.Errorf("gobind_bridge.go missing flattened SentryHostProxy fragment %q", want)
		}
	}

	// Verify diamond interface deduplicates Base.Ping to exactly one method on gobindProxy_1_Diamond.
	pingID := findIfaceMethodID(t, mod, "proxy", "Base", "Ping")
	if n := strings.Count(brSrc, "func (_p *gobindProxy_1_Diamond) Ping("); n != 1 {
		t.Errorf("Diamond.Ping method count = %d, want 1", n)
	}
	if !strings.Contains(brSrc, fmt.Sprintf("gobindInvokeKotlinSync(%d, _p.handle, nil)", pingID)) {
		t.Errorf("Diamond.Ping did not dispatch using Base.Ping method_id %d", pingID)
	}
}

func TestEmitMinimalModulesHaveMinimalImports(t *testing.T) {
	t.Run("tiny sync unit function", func(t *testing.T) {
		src := `package tiny
//gobind:export
func Ping() {}
`
		fset, inputs, imp := typeCheckPackagesWithImporter(t, []testPkgSpec{
			{importPath: "example.com/tiny", files: map[string]string{"tiny.go": src}},
		})
		mod, err := analyzeModule(fset, analyzeConfig{
			libName:        "tiny",
			kotlinPackage:  "com.example",
			runtimePackage: "com.example.rt",
		}, inputs)
		if err != nil {
			t.Fatalf("analyzeModule: %v", err)
		}

		outDir := t.TempDir()
		if err := emitGoBridge(outDir, mod, nil); err != nil {
			t.Fatalf("emitGoBridge: %v", err)
		}
		files := readEmittedFiles(t, outDir)
		typeCheckEmittedBridge(t, fset, imp, nil, files)

		mainFile := parseAndCheckImports(t, "gobind_main.go", files["gobind_main.go"])
		if len(mainFile.Imports) != 0 {
			t.Errorf("tiny gobind_main.go imports = %d, want 0", len(mainFile.Imports))
		}

		brFile := parseAndCheckImports(t, "gobind_bridge.go", files["gobind_bridge.go"])
		if len(brFile.Imports) != 2 {
			t.Errorf("tiny gobind_bridge.go imports = %d, want 2 (C + example.com/tiny)\n%s", len(brFile.Imports), files["gobind_bridge.go"])
		}
	})

	t.Run("record-only module omits C import", func(t *testing.T) {
		src := `package rec
//gobind:record
type Empty struct{}
`
		fset, inputs, imp := typeCheckPackagesWithImporter(t, []testPkgSpec{
			{importPath: "example.com/rec", files: map[string]string{"rec.go": src}},
		})
		mod, err := analyzeModule(fset, analyzeConfig{
			libName:        "rec",
			kotlinPackage:  "com.example",
			runtimePackage: "com.example.rt",
		}, inputs)
		if err != nil {
			t.Fatalf("analyzeModule: %v", err)
		}

		outDir := t.TempDir()
		if err := emitGoBridge(outDir, mod, nil); err != nil {
			t.Fatalf("emitGoBridge: %v", err)
		}
		files := readEmittedFiles(t, outDir)
		typeCheckEmittedBridge(t, fset, imp, nil, files)
		brFile := parseAndCheckImports(t, "gobind_bridge.go", files["gobind_bridge.go"])
		for _, imp := range brFile.Imports {
			if imp.Path.Value == `"C"` {
				t.Errorf("record-only gobind_bridge.go must not import C")
			}
		}
	})

	t.Run("sync non-error kotlin callback omits context and errors", func(t *testing.T) {
		src := `package cb
//gobind:object
type Box struct{}

//gobind:export
type Sink interface {
	Push(b *Box) []byte
	Pull() *Box
}

//gobind:export
func Register(s Sink) {}
`
		fset, inputs, imp := typeCheckPackagesWithImporter(t, []testPkgSpec{
			{importPath: "example.com/cb", files: map[string]string{"cb.go": src}},
		})
		mod, err := analyzeModule(fset, analyzeConfig{
			libName:        "cb",
			kotlinPackage:  "com.example",
			runtimePackage: "com.example.rt",
		}, inputs)
		if err != nil {
			t.Fatalf("analyzeModule: %v", err)
		}

		outDir := t.TempDir()
		if err := emitGoBridge(outDir, mod, nil); err != nil {
			t.Fatalf("emitGoBridge: %v", err)
		}
		files := readEmittedFiles(t, outDir)
		typeCheckEmittedBridge(t, fset, imp, nil, files)
		brFile := parseAndCheckImports(t, "gobind_bridge.go", files["gobind_bridge.go"])
		for _, imp := range brFile.Imports {
			if imp.Path.Value == `"context"` || imp.Path.Value == `"errors"` {
				t.Errorf("sync non-error callback bridge unexpectedly imported %s", imp.Path.Value)
			}
		}
	})
}

func TestEmitDeterminism(t *testing.T) {
	aSrc := `package alpha
//gobind:export
func A() int32 { return 1 }
`
	bSrc := `package beta
//gobind:export
func B(s string) string { return s }
`
	fset, inputs := typeCheckPackages(t, []testPkgSpec{
		{importPath: "example.com/alpha", files: map[string]string{"a.go": aSrc}},
		{importPath: "example.com/beta", files: map[string]string{"b.go": bSrc}},
	})
	cfg := analyzeConfig{
		libName:        "det",
		kotlinPackage:  "com.example",
		runtimePackage: "com.example.rt",
	}
	mod1, err := analyzeModule(fset, cfg, inputs)
	if err != nil {
		t.Fatalf("analyzeModule 1: %v", err)
	}
	mod2, err := analyzeModule(fset, cfg, []packageInput{inputs[1], inputs[0]})
	if err != nil {
		t.Fatalf("analyzeModule 2: %v", err)
	}

	dir1, dir2 := t.TempDir(), t.TempDir()
	if err := emitGoBridge(dir1, mod1, []string{"example.com/initB", "example.com/initA"}); err != nil {
		t.Fatalf("emit 1: %v", err)
	}
	if err := emitGoBridge(dir2, mod2, []string{"example.com/initA", "example.com/initB", "example.com/initA"}); err != nil {
		t.Fatalf("emit 2: %v", err)
	}

	for _, name := range []string{"gobind_main.go", "gobind_abi.h", "gobind_runtime.go", "gobind_bridge.go"} {
		b1, err := os.ReadFile(filepath.Join(dir1, name))
		if err != nil {
			t.Fatalf("read %s (1): %v", name, err)
		}
		b2, err := os.ReadFile(filepath.Join(dir2, name))
		if err != nil {
			t.Fatalf("read %s (2): %v", name, err)
		}
		if !bytes.Equal(b1, b2) {
			t.Errorf("%s differs across input orders", name)
		}
	}
}

func readEmittedFiles(t *testing.T, dir string) map[string]string {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("ReadDir(%s): %v", dir, err)
	}
	want := map[string]bool{
		"gobind_main.go":    true,
		"gobind_abi.h":      true,
		"gobind_runtime.go": true,
		"gobind_bridge.go":  true,
	}
	if len(entries) != len(want) {
		t.Fatalf("emitted %d files, want exactly %d", len(entries), len(want))
	}
	out := make(map[string]string, len(want))
	for _, ent := range entries {
		if !want[ent.Name()] {
			t.Fatalf("unexpected emitted file %q", ent.Name())
		}
		raw, err := os.ReadFile(filepath.Join(dir, ent.Name()))
		if err != nil {
			t.Fatalf("read %s: %v", ent.Name(), err)
		}
		out[ent.Name()] = string(raw)
	}
	return out
}

func parseAndCheckImports(t *testing.T, filename, src string) *ast.File {
	t.Helper()
	fset := token.NewFileSet()
	file, err := parser.ParseFile(fset, filename, src, parser.ParseComments)
	if err != nil {
		t.Fatalf("parse %s failed: %v\n%s", filename, err, src)
	}

	usedIdents := map[string]bool{}
	ast.Inspect(file, func(n ast.Node) bool {
		if sel, ok := n.(*ast.SelectorExpr); ok {
			if id, ok := sel.X.(*ast.Ident); ok {
				usedIdents[id.Name] = true
			}
		}
		return true
	})

	for _, imp := range file.Imports {
		if imp.Name != nil && imp.Name.Name == "_" {
			continue
		}
		impPath, err := strconv.Unquote(imp.Path.Value)
		if err != nil {
			t.Fatalf("%s: unquote import %s: %v", filename, imp.Path.Value, err)
		}
		localName := path.Base(impPath)
		if imp.Name != nil {
			localName = imp.Name.Name
		}
		if !usedIdents[localName] {
			t.Errorf("%s: unused import %q (local name %q)\n%s", filename, impPath, localName, src)
		}
	}
	return file
}

func assertCgoIncludeOnly(t *testing.T, filename, src string) {
	t.Helper()
	const wantPreamble = "/*\n#include \"gobind_abi.h\"\n*/\nimport \"C\""
	if !strings.Contains(src, wantPreamble) {
		t.Errorf("%s must contain exact cgo preamble %q", filename, wantPreamble)
	}
}

func findMethodID(t *testing.T, mod *irpb.Module, pkgName, handleName, methodName string) uint32 {
	t.Helper()
	for _, pkg := range mod.Packages {
		if pkg.GoName != pkgName {
			continue
		}
		for _, h := range pkg.Handles {
			if h.GoName != handleName {
				continue
			}
			for _, m := range h.Methods {
				if m.GoName == methodName {
					return m.MethodId
				}
			}
		}
	}
	t.Fatalf("method %s.%s.%s not found", pkgName, handleName, methodName)
	return 0
}

func findIfaceMethodID(t *testing.T, mod *irpb.Module, pkgName, ifaceName, methodName string) uint32 {
	t.Helper()
	for _, pkg := range mod.Packages {
		if pkg.GoName != pkgName {
			continue
		}
		for _, iface := range pkg.Interfaces {
			if iface.GoName != ifaceName {
				continue
			}
			for _, m := range iface.Methods {
				if m.GoName == methodName {
					return m.MethodId
				}
			}
		}
	}
	t.Fatalf("interface method %s.%s.%s not found", pkgName, ifaceName, methodName)
	return 0
}
