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

const testRTGoPkg = "example.com/gobindrt"

const richProxySrc = `package proxy

import "context"

//gobind:export
type Base interface { Ping() int32 }
//gobind:export
type Left interface { Base; LeftOp() }
//gobind:export
type Right interface { Base; RightOp() }
//gobind:export
type Diamond interface { Left; Right }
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
type SentryHostProxy interface { ProcessHost; AssetFiles }
`

const richEngineSrc = `package engine

import (
	"context"

	"example.com/proxy"
)

//gobind:record
type Empty struct{}
//gobind:record
type StreamDescriptors struct { MemoryFD, ControlFD int32 }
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
type Bidi interface { Echo(s string) string }
//gobind:export
type Host interface {
	Exec(ctx context.Context, cmd string, listener ExecSessionListener) (proxy.SpawnedExecutor, error)
	EchoHandle(ctx context.Context, d *Daemon) (*Daemon, error)
	SyncHandle(d *Daemon) (*Daemon, error)
	SyncRecord(r NestedRecord) (NestedRecord, error)
	SyncNoErrRecord() NestedRecord
	AsyncRecord(ctx context.Context) (NestedRecord, error)
	AsyncBytes(ctx context.Context, b []byte) ([]byte, error)
	AsyncString(ctx context.Context, flag bool) (string, error)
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
func AsyncRecord(ctx context.Context, r NestedRecord) (NestedRecord, error) { return r, nil }
//gobind:export
func AsyncScalar(ctx context.Context, b bool) (float32, error) { return 0, nil }
//gobind:export
func RoundTripEmpty(e Empty) Empty { return e }
//gobind:direct buf
func (d *Daemon) WriteMixed(os string, buf []byte, off uint64, extra []byte) (int32, error) { return 0, nil }
func (d *Daemon) Describe() NestedRecord { return NestedRecord{} }
func (d *Daemon) Stop(ctx context.Context) error { return nil }
`

func TestEmitGoBridgeRichModule(t *testing.T) {
	fset, inputs, imp := typeCheckPackagesWithImporter(t, []testPkgSpec{
		{importPath: "example.com/proxy", files: map[string]string{"proxy.go": richProxySrc}},
		{importPath: "example.com/engine", files: map[string]string{"engine.go": richEngineSrc}},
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
	if err := emitGoBridge(outDir, mod, testRTGoPkg, initPkgs); err != nil {
		t.Fatalf("emitGoBridge failed: %v", err)
	}

	files := readEmittedFiles(t, outDir)
	typeCheckEmittedBridge(t, fset, imp, testRTGoPkg, initPkgs, files)
	for name, content := range files {
		if strings.Contains(content, "jni.h") || strings.Contains(content, "JNI") {
			t.Errorf("%s must not reference JNI", name)
		}
	}

	verifyRichMainFile(t, files["gobind_main.go"])
	verifyRichBridgeInvariants(t, mod, files["gobind_bridge.go"])
}

func TestEmitGoBridgeSlices(t *testing.T) {
	src := `package sl

import "context"

//gobind:record
type Leaf struct {
	Code  uint32
	Blobs [][]byte
}

//gobind:record
type Tree struct {
	Leaves []Leaf
	Matrix [][]int32
}

//gobind:export
type Host interface {
	SyncFetch(ids []uint32) ([]Tree, error)
	AsyncFetch(ctx context.Context, tags []string) ([][]int32, error)
}

//gobind:export
func EchoSync(in []Tree) []Tree { return in }

//gobind:export
func EchoAsync(ctx context.Context, h Host, in [][]string) ([]Leaf, error) { return nil, nil }
`
	files := emitSinglePkg(t, "example.com/sl", "sl.go", src)
	brSrc := files["gobind_bridge.go"]
	parseAndCheckImports(t, "gobind_bridge.go", brSrc)
	assertContainsAll(t, "gobind_bridge.go", brSrc, []string{
		"gobindWriteSlice_",
		"gobindReadSlice_",
		"ReadSliceLen()",
	})
}

func verifyRichMainFile(t *testing.T, mainSrc string) {
	t.Helper()
	mainFile := parseAndCheckImports(t, "gobind_main.go", mainSrc)
	assertCgoStdintPreamble(t, "gobind_main.go", mainSrc)

	var blankImports []string
	var sawRT bool
	for _, imp := range mainFile.Imports {
		if imp.Name != nil && imp.Name.Name == "_" {
			blankImports = append(blankImports, imp.Path.Value)
		}
		if imp.Name != nil && imp.Name.Name == "gobindrt" && imp.Path.Value == strconv.Quote(testRTGoPkg) {
			sawRT = true
		}
	}
	if !sawRT {
		t.Errorf("gobind_main.go missing gobindrt import %q", testRTGoPkg)
	}
	wantBlank := []string{`"example.com/a_init"`, `"example.com/z_init"`}
	if len(blankImports) != len(wantBlank) || blankImports[0] != wantBlank[0] || blankImports[1] != wantBlank[1] {
		t.Errorf("gobind_main.go blank imports = %v, want %v", blankImports, wantBlank)
	}

	assertContainsAll(t, "gobind_main.go", mainSrc, []string{
		"//export gobind_init_callbacks",
		"//export gobind_free",
		"//export gobind_alloc",
		"//export gobind_release_handle",
		"//export gobind_clone_handle",
		"//export gobind_cancel_go_call",
		"//export gobind_complete_kotlin_call",
		"func gobind_complete_kotlin_call(cbID C.int64_t, status C.int32_t, scalar C.int64_t, dataPtr unsafe.Pointer, dataLen C.int32_t)",
	})
}

func verifyRichBridgeInvariants(t *testing.T, mod *irpb.Module, brSrc string) {
	t.Helper()
	parseAndCheckImports(t, "gobind_bridge.go", brSrc)
	assertCgoStdintPreamble(t, "gobind_bridge.go", brSrc)

	assertContainsAll(t, "gobind_bridge.go", brSrc, []string{
		"defer gobindrt.RecoverFrame(_frame, &_ret)",
		"defer gobindrt.RecoverAsyncStart(&_retErr)",
		"gobindrt.AllocErrBlock(",
		"runtime.AddCleanup(p, gobindrt.DropKotlinHandle, h)",
		"runtime.KeepAlive(_p)",
		"gobindrt.DirectSlice(",
		"gobindrt.TakeHandle(",
		`"nil handle returned"`,
		`"nil interface handle"`,
		"errors.Is(_callErr, context.Canceled) || errors.Is(_ctx.Err(), context.Canceled)",
		"gobindrt.WriteFrameString(_frame, gobindrt.StatusOK, _res)",
		"gobindrt.WriteFrameBytes(_frame, gobindrt.StatusOK, _res)",
		"gobindrt.NewFrameWriter(_frame)",
		"_w.FinishFrame(_frame, gobindrt.StatusOK)",
		`panic("gobind: uncaught exception in Kotlin callback SentryHostProxy.ContainerExited: " + _msg)`,
		`panic("gobind: uncaught exception in Kotlin callback Host.SyncNoErrRecord: " + _msg)`,
		"panic(_err.Error())",
	})

	writeMixedID := findMethodID(t, mod, "engine", "Daemon", "WriteMixed")
	wantSig := fmt.Sprintf(
		"func gobind_m%d(_handle C.int64_t, _p1Ptr unsafe.Pointer, _p1Len C.int32_t, _p2 C.int64_t, _argsPtr unsafe.Pointer, _argsLen C.int32_t, _frame unsafe.Pointer) (_retStatus C.int32_t)",
		writeMixedID,
	)
	if !strings.Contains(brSrc, wantSig) {
		t.Errorf("missing expected WriteMixed signature %q", wantSig)
	}
	if strings.Contains(brSrc, " os ") || strings.Contains(brSrc, "(os ") {
		t.Errorf("gobind_bridge.go leaked Go parameter name 'os'")
	}

	openAssetID := findIfaceMethodID(t, mod, "proxy", "AssetFiles", "OpenAssetFD")
	spawnExecID := findIfaceMethodID(t, mod, "proxy", "ProcessHost", "SpawnExecutor")
	contExitID := findIfaceMethodID(t, mod, "proxy", "ProcessHost", "ContainerExited")
	pingID := findIfaceMethodID(t, mod, "proxy", "Base", "Ping")
	assertContainsAll(t, "gobind_bridge.go", brSrc, []string{
		"func (_p *gobindProxy_1_SentryHostProxy) OpenAssetFD(",
		fmt.Sprintf("gobindrt.InvokeKotlinAsync(_cbID, %d, _p.handle, 0, _argsPtr, int32(len(_p0)))", openAssetID),
		"func (_p *gobindProxy_1_SentryHostProxy) SpawnExecutor(",
		fmt.Sprintf("gobindrt.InvokeKotlinAsync(_cbID, %d, _p.handle, _p0, nil, 0)", spawnExecID),
		"func (_p *gobindProxy_1_SentryHostProxy) ContainerExited(",
		fmt.Sprintf("gobindrt.InvokeKotlinSyncScalar(%d, _p.handle, _p0, nil, 0)", contExitID),
		fmt.Sprintf("gobindrt.InvokeKotlinSyncScalar(%d, _p.handle, 0, nil, 0)", pingID),
	})
	if n := strings.Count(brSrc, "func (_p *gobindProxy_1_Diamond) Ping("); n != 1 {
		t.Errorf("Diamond.Ping method count = %d, want 1", n)
	}
}

func TestEmitMultiIfaceRollbackOrder(t *testing.T) {
	src := `package multi
//gobind:object
type Box struct{}

//gobind:export
type Alpha interface { Ping() }

//gobind:export
type Beta interface { Pong() }

//gobind:export
func Combine(a Alpha, b *Box, label string, c Beta) error { return nil }
`
	fset, inputs, imp := typeCheckPackagesWithImporter(t, []testPkgSpec{
		{importPath: "example.com/multi", files: map[string]string{"multi.go": src}},
	})
	mod, err := analyzeModule(fset, analyzeConfig{
		libName:        "multi",
		kotlinPackage:  "com.example",
		runtimePackage: "com.example.rt",
	}, inputs)
	if err != nil {
		t.Fatalf("analyzeModule: %v", err)
	}

	outDir := t.TempDir()
	const customRTPkg = "example.com/custom/gobindrt"
	if err := emitGoBridge(outDir, mod, customRTPkg, nil); err != nil {
		t.Fatalf("emitGoBridge: %v", err)
	}
	files := readEmittedFiles(t, outDir)
	typeCheckEmittedBridge(t, fset, imp, customRTPkg, nil, files)
	brSrc := files["gobind_bridge.go"]

	orderedFragments := []string{
		"_ifaceCommitted := false",
		"gobindrt.DropKotlinHandle(int64(_p0))",
		"gobindrt.DropKotlinHandle(int64(_p3))",
		"if _p0 == 0 {",
		"_raw1, _ok1 := gobindrt.GetHandle(int64(_p1))",
		"_arg2, _wireErr = _r.ReadString()",
		"if _p3 == 0 {",
		"_arg0 := newGobindProxy_0_Alpha(int64(_p0))",
		"_arg3 := newGobindProxy_0_Beta(int64(_p3))",
		"_ifaceCommitted = true",
	}
	pos := -1
	for _, frag := range orderedFragments {
		next := strings.Index(brSrc, frag)
		if next < 0 {
			t.Fatalf("missing expected fragment %q\n%s", frag, brSrc)
		}
		if next <= pos {
			t.Fatalf("fragment %q appeared out of order (at %d, previous %d)\n%s", frag, next, pos, brSrc)
		}
		pos = next
	}
}

func TestEmitMinimalModulesHaveMinimalImports(t *testing.T) {
	t.Run("tiny sync unit function", func(t *testing.T) {
		files := emitSinglePkg(t, "example.com/tiny", "tiny.go", "package tiny\n//gobind:export\nfunc Ping() {}\n")
		mainFile := parseAndCheckImports(t, "gobind_main.go", files["gobind_main.go"])
		if len(mainFile.Imports) != 3 {
			t.Errorf("tiny gobind_main.go imports = %d, want 3 (C + unsafe + gobindrt)", len(mainFile.Imports))
		}
		brFile := parseAndCheckImports(t, "gobind_bridge.go", files["gobind_bridge.go"])
		if len(brFile.Imports) != 4 {
			t.Errorf("tiny gobind_bridge.go imports = %d, want 4 (C + unsafe + gobindrt + example.com/tiny)\n%s", len(brFile.Imports), files["gobind_bridge.go"])
		}
	})

	t.Run("record-only module omits C and unsafe imports", func(t *testing.T) {
		files := emitSinglePkg(t, "example.com/rec", "rec.go", "package rec\n//gobind:record\ntype Empty struct{}\n")
		brFile := parseAndCheckImports(t, "gobind_bridge.go", files["gobind_bridge.go"])
		for _, imp := range brFile.Imports {
			if imp.Path.Value == `"C"` || imp.Path.Value == `"unsafe"` {
				t.Errorf("record-only gobind_bridge.go must not import %s", imp.Path.Value)
			}
		}
	})

	t.Run("sync non-error kotlin callback omits context and errors and panics on failure", func(t *testing.T) {
		src := `package cb
//gobind:object
type Box struct{}

//gobind:export
type Sink interface {
	Push(b *Box) []byte
	Pull() *Box
	Notice()
}

//gobind:export
func Register(s Sink) {}
`
		files := emitSinglePkg(t, "example.com/cb", "cb.go", src)
		brSrc := files["gobind_bridge.go"]
		brFile := parseAndCheckImports(t, "gobind_bridge.go", brSrc)
		for _, imp := range brFile.Imports {
			if imp.Path.Value == `"context"` || imp.Path.Value == `"errors"` {
				t.Errorf("sync non-error callback bridge unexpectedly imported %s", imp.Path.Value)
			}
		}
		assertContainsAll(t, "gobind_bridge.go", brSrc, []string{
			`panic("gobind: uncaught exception in Kotlin callback Sink.Push: " + _msg)`,
			`panic("gobind: uncaught exception in Kotlin callback Sink.Pull: " + _msg)`,
			`panic("gobind: uncaught exception in Kotlin callback Sink.Notice: " + _msg)`,
			`panic("gobind: invalid handle returned from kotlin")`,
			`_h0 := gobindrt.PutHandle(_p0)`,
			`gobindrt.ReleaseHandle(_h0)`,
		})
	})

	t.Run("proxy releases Go handle table entries on sync and async callback failures", func(t *testing.T) {
		src := `package leak
import "context"

//gobind:object
type Box struct{}

//gobind:export
type Listener interface { OnEvent() }

//gobind:export
type Host interface {
	SyncMulti(tag string, b *Box, l Listener) error
	AsyncSingle(ctx context.Context, b *Box) error
	AsyncMulti(ctx context.Context, tag string, b *Box, l Listener) error
}

//gobind:export
func Register(h Host) {}
`
		files := emitSinglePkg(t, "example.com/leak", "leak.go", src)
		brSrc := files["gobind_bridge.go"]
		assertContainsAll(t, "gobind_bridge.go", brSrc, []string{
			"_h0 := gobindrt.PutHandle(_p0)",
			"_h1 := gobindrt.PutHandle(_p1)",
			"_h2 := gobindrt.PutHandle(_p2)",
			"gobindrt.ReleaseHandle(_h0)",
			"gobindrt.ReleaseHandle(_h1)",
			"gobindrt.ReleaseHandle(_h2)",
		})
	})
}

func TestEmitDeterminismAndRequiredFlags(t *testing.T) {
	aSrc := "package alpha\n//gobind:export\nfunc A() int32 { return 1 }\n"
	bSrc := "package beta\n//gobind:export\nfunc B(s string) string { return s }\n"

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

	if err := emitGoBridge(t.TempDir(), mod1, "", nil); err == nil {
		t.Fatal("emitGoBridge with empty rtGoPkg expected error, got nil")
	}
	if err := run(&cliConfig{
		irOut:          filepath.Join(t.TempDir(), "out.pb"),
		goDir:          t.TempDir(),
		libName:        "det",
		kotlinPackage:  "com.example",
		runtimePackage: "com.example.rt",
		stdlibPkgDir:   "/nonexistent",
		pkgFlags:       []string{"example.com/alpha=a.go"},
	}); err == nil || !strings.Contains(err.Error(), "-rt-go-pkg") {
		t.Fatalf("run without -rt-go-pkg = %v, want -rt-go-pkg error", err)
	}

	dir1, dir2 := t.TempDir(), t.TempDir()
	if err := emitGoBridge(dir1, mod1, testRTGoPkg, []string{"example.com/initB", "example.com/initA"}); err != nil {
		t.Fatalf("emit 1: %v", err)
	}
	if err := emitGoBridge(dir2, mod2, testRTGoPkg, []string{"example.com/initA", "example.com/initB", "example.com/initA"}); err != nil {
		t.Fatalf("emit 2: %v", err)
	}

	for _, name := range []string{"gobind_main.go", "gobind_bridge.go"} {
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

func emitSinglePkg(t *testing.T, impPath, fileName, src string) map[string]string {
	t.Helper()
	fset, inputs, imp := typeCheckPackagesWithImporter(t, []testPkgSpec{
		{importPath: impPath, files: map[string]string{fileName: src}},
	})
	mod, err := analyzeModule(fset, analyzeConfig{
		libName:        "mod",
		kotlinPackage:  "com.example",
		runtimePackage: "com.example.rt",
	}, inputs)
	if err != nil {
		t.Fatalf("analyzeModule: %v", err)
	}
	outDir := t.TempDir()
	if err := emitGoBridge(outDir, mod, testRTGoPkg, nil); err != nil {
		t.Fatalf("emitGoBridge: %v", err)
	}
	files := readEmittedFiles(t, outDir)
	typeCheckEmittedBridge(t, fset, imp, testRTGoPkg, nil, files)
	return files
}

func readEmittedFiles(t *testing.T, dir string) map[string]string {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("ReadDir(%s): %v", dir, err)
	}
	want := map[string]bool{
		"gobind_main.go":   true,
		"gobind_bridge.go": true,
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

func assertContainsAll(t *testing.T, name, src string, wants []string) {
	t.Helper()
	for _, want := range wants {
		if !strings.Contains(src, want) {
			t.Errorf("%s missing %q", name, want)
		}
	}
}

func assertCgoStdintPreamble(t *testing.T, filename, src string) {
	t.Helper()
	const wantPreamble = "/*\n#include <stdint.h>\n*/\nimport \"C\""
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
