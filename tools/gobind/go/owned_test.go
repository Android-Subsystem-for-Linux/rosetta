package main

import (
	"fmt"
	"strings"
	"testing"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
)

const ownedSampleSrc = `package ownedpkg

import "context"

//gobind:object
type Pipe struct{}

//gobind:export
//gobind:owned return
func ProduceSync() []byte { return nil }

//gobind:export
//gobind:direct dst
//gobind:owned src
//gobind:owned return
func MixSync(dst []byte, tag string, src []byte) ([]byte, error) { return src, nil }

//gobind:export
//gobind:owned return
func ProduceAsync(ctx context.Context) ([]byte, error) { return nil, nil }

//gobind:export
//gobind:owned a
//gobind:owned b
func ConsumeAsync(ctx context.Context, a []byte, b []byte) (int64, error) { return 0, nil }

//gobind:owned in
//gobind:owned return
func (p *Pipe) SyncTransform(in []byte) []byte { return in }

//gobind:owned payload
//gobind:owned return
func (p *Pipe) AsyncTransform(ctx context.Context, tag string, payload []byte, count int32) ([]byte, error) {
	return payload, nil
}
`

func TestAnalyzeOwnedBuffers(t *testing.T) {
	fset, inputs := typeCheckPackages(t, []testPkgSpec{
		{importPath: "example.com/ownedpkg", files: map[string]string{"owned.go": ownedSampleSrc}},
	})
	mod, err := analyzeModule(fset, analyzeConfig{
		libName:        "ownedpkg",
		kotlinPackage:  "com.example",
		runtimePackage: "com.example.rt",
	}, inputs)
	if err != nil {
		t.Fatalf("analyzeModule failed: %v", err)
	}

	pkg := mod.Packages[0]
	byName := map[string]*irpb.Function{}
	for _, fn := range pkg.Functions {
		byName[fn.GoName] = fn
	}
	for _, m := range pkg.Handles[0].Methods {
		byName["Pipe."+m.GoName] = m
	}

	checkFlags := func(name string, hasCtx, retOwned bool, wantDirect, wantOwned []bool) {
		t.Helper()
		fn := byName[name]
		if fn == nil {
			t.Fatalf("missing function %s", name)
		}
		if fn.HasContext != hasCtx || fn.ReturnOwnedBuffer != retOwned {
			t.Errorf("%s: (hasCtx=%v, retOwned=%v), want (%v, %v)", name, fn.HasContext, fn.ReturnOwnedBuffer, hasCtx, retOwned)
		}
		if len(fn.Params) != len(wantDirect) {
			t.Fatalf("%s: params len = %d, want %d", name, len(fn.Params), len(wantDirect))
		}
		for i, p := range fn.Params {
			if p.DirectBuffer != wantDirect[i] || p.OwnedBuffer != wantOwned[i] {
				t.Errorf("%s param %d (%s): (direct=%v, owned=%v), want (%v, %v)",
					name, i, p.GoName, p.DirectBuffer, p.OwnedBuffer, wantDirect[i], wantOwned[i])
			}
		}
	}

	checkFlags("ProduceSync", false, true, nil, nil)
	checkFlags("MixSync", false, true, []bool{true, false, false}, []bool{false, false, true})
	checkFlags("ProduceAsync", true, true, nil, nil)
	checkFlags("ConsumeAsync", true, false, []bool{false, false}, []bool{true, true})
	checkFlags("Pipe.SyncTransform", false, true, []bool{false}, []bool{true})
	checkFlags("Pipe.AsyncTransform", true, true, []bool{false, false, false}, []bool{false, true, false})
}

func TestAnalyzeRejectsInvalidOwnedDirectives(t *testing.T) {
	for _, tc := range invalidOwnedCases {
		t.Run(tc.name, func(t *testing.T) {
			fset, inputs := typeCheckPackages(t, []testPkgSpec{
				{importPath: "example.com/badowned", files: map[string]string{"bad.go": tc.src}},
			})
			_, err := analyzeModule(fset, analyzeConfig{
				libName:        "badowned",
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

type invalidOwnedCase struct {
	name    string
	src     string
	wantErr string
}

var invalidOwnedCases = []invalidOwnedCase{
	{
		name:    "owned param on interface method",
		src:     "package badowned\n//gobind:export\ntype I interface {\n\t//gobind:owned b\n\tRead(b []byte)\n}\n",
		wantErr: "not allowed on interface member",
	},
	{
		name:    "owned return on interface method",
		src:     "package badowned\n//gobind:export\ntype I interface {\n\t//gobind:owned return\n\tRead() []byte\n}\n",
		wantErr: "not allowed on interface member",
	},
	{
		name:    "owned on record type",
		src:     "package badowned\n//gobind:record\n//gobind:owned x\ntype R struct { X int32 }\n",
		wantErr: "//gobind:owned is only valid on functions and methods",
	},
	{
		name:    "owned return on object type",
		src:     "package badowned\n//gobind:object\n//gobind:owned return\ntype O struct{}\n",
		wantErr: "//gobind:owned is only valid on functions and methods",
	},
	{
		name:    "owned on grouped type block",
		src:     "package badowned\n//gobind:owned return\ntype (\n\tA struct{}\n\tB struct{}\n)\n",
		wantErr: "grouped type block",
	},
	{
		name:    "owned on struct field",
		src:     "package badowned\n//gobind:record\ntype R struct {\n\t//gobind:owned return\n\tData []byte\n}\n",
		wantErr: "not allowed on struct field",
	},
	{
		name:    "owned on unexported top-level func",
		src:     "package badowned\n//gobind:export\n//gobind:owned b\nfunc helper(b []byte) {}\n",
		wantErr: "gobind directive on unexported function",
	},
	{
		name:    "owned on top-level func missing export",
		src:     "package badowned\n//gobind:owned b\nfunc Helper(b []byte) {}\n",
		wantErr: "must be annotated with //gobind:export",
	},
	{
		name:    "owned param on unexported object method",
		src:     "package badowned\n//gobind:object\ntype O struct{}\n//gobind:owned b\nfunc (*O) helper(b []byte) {}\n",
		wantErr: "//gobind:owned on unexported method",
	},
	{
		name:    "owned return on unexported object method",
		src:     "package badowned\n//gobind:object\ntype O struct{}\n//gobind:owned return\nfunc (*O) helper() []byte { return nil }\n",
		wantErr: "//gobind:owned on unexported method",
	},
	{
		name:    "owned on method of non-object struct",
		src:     "package badowned\ntype Plain struct{}\n//gobind:owned b\nfunc (*Plain) Read(b []byte) {}\n",
		wantErr: "requires Plain to be annotated with //gobind:object",
	},
	{
		name:    "owned return on method of record struct",
		src:     "package badowned\n//gobind:record\ntype R struct { X int32 }\n//gobind:owned return\nfunc (R) Bytes() []byte { return nil }\n",
		wantErr: "requires R to be annotated with //gobind:object",
	},
	{
		name:    "owned on non-bytes param",
		src:     "package badowned\n//gobind:export\n//gobind:owned s\nfunc Take(s string) {}\n",
		wantErr: "//gobind:owned param \"s\" must have type []byte",
	},
	{
		name:    "owned return on non-bytes return",
		src:     "package badowned\n//gobind:export\n//gobind:owned return\nfunc Give() string { return \"\" }\n",
		wantErr: "//gobind:owned return requires a []byte return value",
	},
	{
		name:    "owned return on void function",
		src:     "package badowned\n//gobind:export\n//gobind:owned return\nfunc Give() {}\n",
		wantErr: "//gobind:owned return requires a []byte return value",
	},
	{
		name:    "owned return on error-only function",
		src:     "package badowned\n//gobind:export\n//gobind:owned return\nfunc Give() error { return nil }\n",
		wantErr: "//gobind:owned return requires a []byte return value",
	},
	{
		name:    "owned return on async func without error return",
		src:     "package badowned\nimport \"context\"\n//gobind:export\n//gobind:owned return\nfunc Give(ctx context.Context) []byte { return nil }\n",
		wantErr: "must return error",
	},
	{
		name:    "duplicate owned param",
		src:     "package badowned\n//gobind:export\n//gobind:owned b\n//gobind:owned b\nfunc Take(b []byte) {}\n",
		wantErr: "duplicate //gobind:owned for param \"b\"",
	},
	{
		name:    "duplicate owned return",
		src:     "package badowned\n//gobind:export\n//gobind:owned return\n//gobind:owned return\nfunc Give() []byte { return nil }\n",
		wantErr: "duplicate //gobind:owned return",
	},
	{
		name:    "unknown owned param",
		src:     "package badowned\n//gobind:export\n//gobind:owned missing\nfunc Take(b []byte) {}\n",
		wantErr: "//gobind:owned references unknown parameter \"missing\"",
	},
	{
		name:    "owned referencing ctx param",
		src:     "package badowned\nimport \"context\"\n//gobind:export\n//gobind:owned ctx\nfunc Take(ctx context.Context, b []byte) error { return nil }\n",
		wantErr: "//gobind:owned references unknown parameter \"ctx\"",
	},
	{
		name:    "conflicting direct and owned on same param",
		src:     "package badowned\n//gobind:export\n//gobind:direct b\n//gobind:owned b\nfunc Take(b []byte) {}\n",
		wantErr: "cannot have both //gobind:direct and //gobind:owned",
	},
	{
		name:    "owned missing argument",
		src:     "package badowned\n//gobind:export\n//gobind:owned\nfunc Take(b []byte) {}\n",
		wantErr: "//gobind:owned expects a parameter name or \"return\"",
	},
	{
		name:    "owned extra argument",
		src:     "package badowned\n//gobind:export\n//gobind:owned a b\nfunc Take(a, b []byte) {}\n",
		wantErr: "//gobind:owned expects a parameter name or \"return\"",
	},
	{
		name:    "dangling owned directive inside body",
		src:     "package badowned\nfunc Foo() {\n\t//gobind:owned return\n\t_ = 1\n}\n",
		wantErr: "misplaced or dangling gobind directive",
	},
}

func TestEmitOwnedBuffers(t *testing.T) {
	fset, inputs, imp := typeCheckPackagesWithImporter(t, []testPkgSpec{
		{importPath: "example.com/ownedpkg", files: map[string]string{"owned.go": ownedSampleSrc}},
	})
	mod, err := analyzeModule(fset, analyzeConfig{
		libName:        "ownedpkg",
		kotlinPackage:  "com.example",
		runtimePackage: "com.example.rt",
	}, inputs)
	if err != nil {
		t.Fatalf("analyzeModule failed: %v", err)
	}

	outDir := t.TempDir()
	if err := emitGoBridge(outDir, mod, testRTGoPkg, nil); err != nil {
		t.Fatalf("emitGoBridge failed: %v", err)
	}
	files := readEmittedFiles(t, outDir)
	typeCheckEmittedBridge(t, fset, imp, testRTGoPkg, nil, files)

	brSrc := files["gobind_bridge.go"]
	parseAndCheckImports(t, "gobind_bridge.go", brSrc)

	mixID := findFuncID(t, mod, "ownedpkg", "MixSync")
	asyncTxID := findMethodID(t, mod, "ownedpkg", "Pipe", "AsyncTransform")
	consumeID := findFuncID(t, mod, "ownedpkg", "ConsumeAsync")

	assertContainsAll(t, "gobind_bridge.go", brSrc, []string{
		fmt.Sprintf(
			"func gobind_m%d(_p0Ptr unsafe.Pointer, _p0Len C.int32_t, _p2Ptr unsafe.Pointer, _p2Len C.int32_t, _argsPtr unsafe.Pointer, _argsLen C.int32_t, _frame unsafe.Pointer) (_retStatus C.int32_t)",
			mixID,
		),
		fmt.Sprintf(
			"func gobind_m%d(_callID C.int64_t, _handle C.int64_t, _p1Ptr unsafe.Pointer, _p1Len C.int32_t, _p2 C.int32_t, _argsPtr unsafe.Pointer, _argsLen C.int32_t) (_retErr unsafe.Pointer)",
			asyncTxID,
		),
		fmt.Sprintf(
			"func gobind_m%d(_callID C.int64_t, _p0Ptr unsafe.Pointer, _p0Len C.int32_t, _p1Ptr unsafe.Pointer, _p1Len C.int32_t) (_retErr unsafe.Pointer)",
			consumeID,
		),
		"_pinID, _pinAddr, _pinLen := gobindrt.PinOwnedReturn(_res)",
		"_pinID, _pinAddr, _pinLen := gobindrt.PinOwnedReturn(_res, _arg0, _arg2)",
		"_pinID, _pinAddr, _pinLen := gobindrt.PinOwnedReturn(_res, _arg0)",
		"_ret = gobindrt.WriteFrameOwned(_frame, _pinID, _pinAddr, _pinLen)",
		"gobindrt.SendGoDoneOwned(_cid, _res)",
		"gobindrt.SendGoDoneOwned(_cid, _res, _arg1)",
		"gobindrt.SendGoDone(_cid, gobindrt.StatusOK, _res, nil)",
	})
}
