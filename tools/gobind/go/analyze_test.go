package main

import (
	"bytes"
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"go/types"
	"strings"
	"testing"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
	"google.golang.org/protobuf/proto"
)

type testPkgSpec struct {
	importPath string
	files      map[string]string
}

type mapImporter struct {
	pkgs map[string]*types.Package
}

func (m *mapImporter) Import(path string) (*types.Package, error) {
	if p, ok := m.pkgs[path]; ok {
		return p, nil
	}
	return nil, fmt.Errorf("unexpected test import %q", path)
}

func syntheticStdlibPkgs(t *testing.T, fset *token.FileSet) map[string]*types.Package {
	t.Helper()
	stubs := map[string]string{
		"context": `package context
type Context interface {
	Done() <-chan struct{}
	Err() error
}
type CancelFunc func()
var Canceled error
func Background() Context { return nil }
func WithCancel(parent Context) (Context, CancelFunc) { return parent, func() {} }
`,
		"sync": `package sync
type Mutex struct{}
func (*Mutex) Lock() {}
func (*Mutex) Unlock() {}
`,
	}
	pkgs := make(map[string]*types.Package, len(stubs))
	for impPath, src := range stubs {
		f, err := parser.ParseFile(fset, impPath+".go", src, 0)
		if err != nil {
			t.Fatalf("parse stdlib stub %s: %v", impPath, err)
		}
		pkg, err := (&types.Config{}).Check(impPath, fset, []*ast.File{f}, nil)
		if err != nil {
			t.Fatalf("typecheck stdlib stub %s: %v", impPath, err)
		}
		pkgs[impPath] = pkg
	}
	return pkgs
}

func typeCheckPackages(t *testing.T, specs []testPkgSpec) (*token.FileSet, []packageInput) {
	t.Helper()
	fset, inputs, _ := typeCheckPackagesWithImporter(t, specs)
	return fset, inputs
}

func typeCheckPackagesWithImporter(t *testing.T, specs []testPkgSpec) (*token.FileSet, []packageInput, *mapImporter) {
	t.Helper()
	fset := token.NewFileSet()
	imp := &mapImporter{
		pkgs: syntheticStdlibPkgs(t, fset),
	}
	inputs := make([]packageInput, 0, len(specs))
	for _, spec := range specs {
		var files []*ast.File
		for name, src := range spec.files {
			f, err := parser.ParseFile(fset, name, src, parser.ParseComments)
			if err != nil {
				t.Fatalf("parse %s: %v", name, err)
			}
			files = append(files, f)
		}
		conf := types.Config{Importer: imp}
		pkg, err := conf.Check(spec.importPath, fset, files, nil)
		if err != nil {
			t.Fatalf("typecheck %s: %v", spec.importPath, err)
		}
		imp.pkgs[spec.importPath] = pkg
		inputs = append(inputs, packageInput{pkg: pkg, files: files})
	}
	return fset, inputs, imp
}

func TestGoToKotlinIdent(t *testing.T) {
	cases := map[string]string{
		"ID":           "id",
		"FD":           "fd",
		"Start":        "start",
		"CPUFeatures":  "cpuFeatures",
		"HTTP2Client":  "http2Client",
		"MemoryFD":     "memoryFD",
		"ControlFD":    "controlFD",
		"OpenAssetFD":  "openAssetFD",
		"SpecJSON":     "specJSON",
		"containerID":  "containerID",
		"WaitExit":     "waitExit",
		"SyscallCheck": "syscallCheck",
	}
	for in, want := range cases {
		if got := goToKotlinIdent(in); got != want {
			t.Errorf("goToKotlinIdent(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestAnalyzeRichModuleAndDirectionPropagation(t *testing.T) {
	proxySrc := `package proxy

import "context"

//gobind:export
type AssetFiles interface {
	// Open an asset by name.
	OpenAssetFD(ctx context.Context, name string) (int64, error)
}

//gobind:export
type SpawnedExecutor interface {
	ID() int64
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
	"sync"

	"example.com/proxy"
)

// Unannotated struct with unsupported map field must be ignored cleanly.
type InternalProbe struct {
	Extra map[string]any
}

// Unannotated function must be ignored cleanly.
func BootWithTransport(m map[string]int) {}

// StreamDescriptors is a POD record.
//gobind:record
type StreamDescriptors struct {
	MemoryFD  int32
	ControlFD int32
}

// NestedRecord embeds another POD record by value.
//gobind:record
type NestedRecord struct {
	Stream StreamDescriptors
	Tag    string
	Flags  uint32
}

//gobind:export
type ExecSessionListener interface {
	OnExit(exitCode int64)
}

//gobind:export
type ExecSession interface {
	Signal(sig int64) error
	WaitExit(ctx context.Context) (int64, error)
}

//gobind:export
type Host interface {
	Exec(ctx context.Context, cmd string, listener ExecSessionListener) (ExecSession, error)
}

//gobind:object
type Daemon struct {
	sync.Mutex
}

// Start boots the daemon.
//gobind:export
func Start(ctx context.Context, host Host, sp proxy.SentryHostProxy) (*Daemon, error) {
	return &Daemon{}, nil
}

func (*Daemon) CPUFeatures() string { return "" }

func (d *Daemon) SyscallCompatibility(os, archName string) string { return os + archName }

//gobind:direct buf
func (d *Daemon) ReadInto(buf []byte, off uint64) (int32, error) { return 0, nil }

func (d *Daemon) Describe() NestedRecord { return NestedRecord{} }

func (d *Daemon) Stop(ctx context.Context) error { return nil }
`

	fset, inputs := typeCheckPackages(t, []testPkgSpec{
		{importPath: "example.com/proxy", files: map[string]string{"proxy.go": proxySrc}},
		{importPath: "example.com/engine", files: map[string]string{"engine.go": engineSrc}},
	})

	cfg := analyzeConfig{
		libName:        "sample",
		kotlinPackage:  "com.example.gobind",
		runtimePackage: "com.example.runtime",
	}
	mod, err := analyzeModule(fset, cfg, inputs)
	if err != nil {
		t.Fatalf("analyzeModule failed: %v", err)
	}

	// Deterministic serialization across reversed input order.
	modRev, err := analyzeModule(fset, cfg, []packageInput{inputs[1], inputs[0]})
	if err != nil {
		t.Fatalf("analyzeModule reversed failed: %v", err)
	}
	b1, err := marshalDeterministicIR(mod)
	if err != nil {
		t.Fatalf("marshal 1: %v", err)
	}
	b2, err := marshalDeterministicIR(modRev)
	if err != nil {
		t.Fatalf("marshal 2: %v", err)
	}
	if !bytes.Equal(b1, b2) {
		t.Fatalf("IR serialization is not deterministic across package input orders")
	}

	// Round-trip unmarshal check.
	var decoded irpb.Module
	if err := proto.Unmarshal(b1, &decoded); err != nil {
		t.Fatalf("unmarshal IR: %v", err)
	}

	if len(mod.Packages) != 2 {
		t.Fatalf("got %d packages, want 2", len(mod.Packages))
	}
	eng := mod.Packages[0]
	prx := mod.Packages[1]
	if eng.GoName != "engine" || prx.GoName != "proxy" {
		t.Fatalf("unexpected package order: %s, %s", eng.GoName, prx.GoName)
	}

	// Verify Daemon ignored embedded sync.Mutex.Lock/Unlock and kept its 5 own methods.
	if len(eng.Handles) != 1 || eng.Handles[0].GoName != "Daemon" {
		t.Fatalf("unexpected handles: %+v", eng.Handles)
	}
	daemon := eng.Handles[0]
	if len(daemon.Methods) != 5 {
		t.Fatalf("Daemon methods = %d, want 5", len(daemon.Methods))
	}

	// Verify ReadInto has direct_buffer = true on buf only.
	var foundReadInto bool
	for _, m := range daemon.Methods {
		if m.GoName == "ReadInto" {
			foundReadInto = true
			if m.HasContext {
				t.Errorf("ReadInto should be sync")
			}
			if !m.Params[0].DirectBuffer || m.Params[1].DirectBuffer {
				t.Errorf("ReadInto direct flags = (%v, %v), want (true, false)", m.Params[0].DirectBuffer, m.Params[1].DirectBuffer)
			}
		}
		if m.GoName == "CPUFeatures" && m.KotlinName != "cpuFeatures" {
			t.Errorf("CPUFeatures kotlin_name = %q, want cpuFeatures", m.KotlinName)
		}
	}
	if !foundReadInto {
		t.Fatalf("missing ReadInto method")
	}

	// Verify fixed-point contravariant/covariant interface direction propagation.
	ifaceDir := map[string][2]bool{}
	for _, pkg := range mod.Packages {
		for _, iface := range pkg.Interfaces {
			ifaceDir[pkg.GoName+"."+iface.GoName] = [2]bool{iface.UsedKotlinToGo, iface.UsedGoToKotlin}
		}
	}
	wantDirs := map[string][2]bool{
		"engine.Host":                {true, false},
		"engine.ExecSession":         {true, false},
		"engine.ExecSessionListener": {false, true},
		"proxy.SentryHostProxy":      {true, false},
		"proxy.ProcessHost":          {true, false},
		"proxy.AssetFiles":           {true, false},
		"proxy.SpawnedExecutor":      {true, false},
	}
	for k, want := range wantDirs {
		if got := ifaceDir[k]; got != want {
			t.Errorf("interface %s direction (kt->go, go->kt) = %v, want %v", k, got, want)
		}
	}

	// Verify unique monotonic method_ids.
	seenIDs := map[uint32]bool{}
	checkID := func(id uint32) {
		if id == 0 || seenIDs[id] {
			t.Errorf("invalid or duplicate method_id %d", id)
		}
		seenIDs[id] = true
	}
	for _, pkg := range mod.Packages {
		for _, fn := range pkg.Functions {
			checkID(fn.MethodId)
		}
		for _, h := range pkg.Handles {
			for _, m := range h.Methods {
				checkID(m.MethodId)
			}
		}
		for _, iface := range pkg.Interfaces {
			for _, m := range iface.Methods {
				checkID(m.MethodId)
			}
		}
	}
}

func TestAnalyzeGroupedTypeSpecs(t *testing.T) {
	src := `package grp

type (
	//gobind:record
	Pair struct {
		A int32
		B int64
	}

	//gobind:object
	Box struct{}
)

//gobind:export
func Make(p Pair) *Box { return &Box{} }
`
	fset, inputs := typeCheckPackages(t, []testPkgSpec{
		{importPath: "example.com/grp", files: map[string]string{"grp.go": src}},
	})
	mod, err := analyzeModule(fset, analyzeConfig{
		libName:        "grp",
		kotlinPackage:  "com.example",
		runtimePackage: "com.example.rt",
	}, inputs)
	if err != nil {
		t.Fatalf("analyzeModule grouped types: %v", err)
	}
	if len(mod.Packages[0].Records) != 1 || len(mod.Packages[0].Handles) != 1 {
		t.Fatalf("expected 1 record and 1 handle, got %d and %d", len(mod.Packages[0].Records), len(mod.Packages[0].Handles))
	}
}

func TestAnalyzeRejectsInvalidInputs(t *testing.T) {
	cases := []struct {
		name    string
		src     string
		wantErr string
	}{
		{
			name: "dangling directive inside func body",
			src: `package bad
func Foo() {
	//gobind:export
	_ = 1
}
`,
			wantErr: "misplaced or dangling gobind directive",
		},
		{
			name: "misspelled directive",
			src: `package bad
//gobind:exports
func Foo() {}
`,
			wantErr: "unknown gobind directive",
		},
		{
			name: "ctx without error return",
			src: `package bad
import "context"
//gobind:export
func Foo(ctx context.Context) int32 { return 0 }
`,
			wantErr: "must return error",
		},
		{
			name: "ctx in non-first position",
			src: `package bad
import "context"
//gobind:export
func Foo(x int32, ctx context.Context) error { return nil }
`,
			wantErr: "only supported as the first parameter",
		},
		{
			name: "direct on async ctx func",
			src: `package bad
import "context"
//gobind:export
//gobind:direct buf
func Foo(ctx context.Context, buf []byte) error { return nil }
`,
			wantErr: "forbidden on context.Context async function",
		},
		{
			name: "direct on non-bytes param",
			src: `package bad
//gobind:export
//gobind:direct s
func Foo(s string) {}
`,
			wantErr: "must have type []byte",
		},
		{
			name: "direct on unknown param",
			src: `package bad
//gobind:export
//gobind:direct missing
func Foo(buf []byte) {}
`,
			wantErr: "unknown parameter",
		},
		{
			name: "direct on interface method",
			src: `package bad
//gobind:export
type I interface {
	//gobind:direct buf
	Read(buf []byte)
}
`,
			wantErr: "not allowed on interface member",
		},
		{
			name: "record with unexported field",
			src: `package bad
//gobind:record
type R struct {
	x int32
}
`,
			wantErr: "unexported field",
		},
		{
			name: "record passed by pointer",
			src: `package bad
//gobind:record
type R struct {
	X int32
}
//gobind:export
func Take(r *R) {}
`,
			wantErr: "must be passed by value",
		},
		{
			name: "object passed by value",
			src: `package bad
//gobind:object
type O struct{}
//gobind:export
func Take(o O) {}
`,
			wantErr: "must be passed as pointer",
		},
		{
			name: "platform-sized int rejected",
			src: `package bad
//gobind:export
func Take(n int) {}
`,
			wantErr: "unsupported basic type int",
		},
		{
			name: "unannotated referenced type rejected",
			src: `package bad
type Secret struct{}
//gobind:export
func Take(s *Secret) {}
`,
			wantErr: "not annotated with //gobind:object",
		},
		{
			name: "unannotated embedded interface rejected",
			src: `package bad
type Base interface { Ping() }
//gobind:export
type Derived interface { Base }
`,
			wantErr: "not annotated with //gobind:export",
		},
		{
			name: "three return values rejected",
			src: `package bad
//gobind:export
func Many() (int32, int32, error) { return 0, 0, nil }
`,
			wantErr: "at most 2 return values",
		},
		{
			name: "grouped type block directive on GenDecl rejected",
			src: `package bad
//gobind:record
type (
	A struct{ X int32 }
	B struct{ Y int32 }
)
`,
			wantErr: "grouped type block",
		},
		{
			name: "anonymous param colliding with explicit arg0 rejected",
			src: `package bad
//gobind:export
func Clash(_ string, arg0 int32) {}
`,
			wantErr: "duplicate Kotlin parameter name \"arg0\"",
		},
		{
			name: "case-normalized duplicate Kotlin param rejected",
			src: `package bad
//gobind:export
func Clash(ID string, id int32) {}
`,
			wantErr: "duplicate Kotlin parameter name \"id\"",
		},
		{
			name: "reserved __gobind_ param prefix rejected",
			src: `package bad
//gobind:export
func Clash(__gobind_frame int32) {}
`,
			wantErr: "reserved gobind prefix",
		},
		{
			name: "duplicate normalized Kotlin record field rejected",
			src: `package bad
//gobind:record
type R struct {
	URL string
	Url string
}
`,
			wantErr: "duplicate Kotlin field name \"url\"",
		},
		{
			name: "slice of handle rejected",
			src: `package bad
//gobind:object
type Box struct{}
//gobind:export
func Take(boxes []*Box) {}
`,
			wantErr: "slice element must be a primitive",
		},
		{
			name: "slice of interface rejected",
			src: `package bad
//gobind:export
type Listener interface { OnEvent() }
//gobind:export
func Take(ls []Listener) {}
`,
			wantErr: "slice element must be a primitive",
		},
		{
			name: "record field slice of handle rejected",
			src: `package bad
//gobind:object
type Box struct{}
//gobind:record
type R struct {
	Boxes []*Box
}
`,
			wantErr: "slice element must be a primitive",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			fset, inputs := typeCheckPackages(t, []testPkgSpec{
				{importPath: "example.com/bad", files: map[string]string{"bad.go": tc.src}},
			})
			_, err := analyzeModule(fset, analyzeConfig{
				libName:        "bad",
				kotlinPackage:  "com.example",
				runtimePackage: "com.example.rt",
			}, inputs)
			if err == nil {
				t.Fatalf("expected error containing %q, got nil", tc.wantErr)
			}
			if !strings.Contains(err.Error(), tc.wantErr) {
				t.Fatalf("error = %q, want substring %q", err.Error(), tc.wantErr)
			}
		})
	}
}

func TestAnalyzeSliceTypesAndNestedRecords(t *testing.T) {
	src := `package sl

import "context"

//gobind:record
type Leaf struct {
	ID    uint32
	Blob  []byte
	Blobs [][]byte
}

//gobind:record
type Tree struct {
	Leaves []Leaf
	Matrix [][]int32
	Names  []string
}

//gobind:export
type Host interface {
	Fetch(ctx context.Context, ids []uint32) ([]Tree, error)
}

//gobind:export
func Echo(in []Tree) []Tree { return in }

//gobind:export
func EchoAsync(ctx context.Context, h Host, in [][]string) ([][]string, error) { return in, nil }
`
	fset, inputs := typeCheckPackages(t, []testPkgSpec{
		{importPath: "example.com/sl", files: map[string]string{"sl.go": src}},
	})
	mod, err := analyzeModule(fset, analyzeConfig{
		libName:        "sl",
		kotlinPackage:  "com.example",
		runtimePackage: "com.example.rt",
	}, inputs)
	if err != nil {
		t.Fatalf("analyzeModule slices failed: %v", err)
	}
	pkg := mod.Packages[0]
	if len(pkg.Records) != 2 {
		t.Fatalf("records = %d, want 2", len(pkg.Records))
	}
	var treeRec *irpb.Record
	for _, r := range pkg.Records {
		if r.GoName == "Tree" {
			treeRec = r
		}
	}
	if treeRec == nil {
		t.Fatalf("Tree record not found")
	}
	if treeRec.Fields[0].Type.GetSlice().GetRecord().GetGoName() != "Leaf" {
		t.Errorf("Tree.Leaves type = %+v, want []Leaf", treeRec.Fields[0].Type)
	}
	if treeRec.Fields[1].Type.GetSlice().GetSlice().GetPrimitive() != irpb.Primitive_INT32 {
		t.Errorf("Tree.Matrix type = %+v, want [][]int32", treeRec.Fields[1].Type)
	}
	if treeRec.Fields[2].Type.GetSlice().GetPrimitive() != irpb.Primitive_STRING {
		t.Errorf("Tree.Names type = %+v, want []string", treeRec.Fields[2].Type)
	}
}
