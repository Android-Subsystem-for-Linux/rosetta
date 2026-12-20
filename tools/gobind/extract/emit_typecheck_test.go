package main

import (
	"go/ast"
	"go/parser"
	"go/token"
	"go/types"
	"strings"
	"testing"
)

func typeCheckEmittedBridge(
	t *testing.T,
	fset *token.FileSet,
	imp *mapImporter,
	initPkgs []string,
	files map[string]string,
) {
	t.Helper()
	addBridgeCheckStubs(t, fset, imp, initPkgs)

	var astFiles []*ast.File
	for _, name := range []string{"gobind_main.go", "gobind_runtime.go", "gobind_bridge.go"} {
		src, ok := files[name]
		if !ok {
			t.Fatalf("missing generated file %s", name)
		}
		// Simulate cgo rewriting lowercase C.<ident> into exported synthetic C.C_<ident>
		// so standard go/types can type-check the entire generated package main.
		rewritten := strings.ReplaceAll(src, "C.", "C.C_")
		f, err := parser.ParseFile(fset, name, rewritten, parser.ParseComments)
		if err != nil {
			t.Fatalf("parse %s: %v\n%s", name, err, src)
		}
		astFiles = append(astFiles, f)
	}

	conf := types.Config{Importer: imp}
	if _, err := conf.Check("main", fset, astFiles, nil); err != nil {
		t.Fatalf("typecheck generated bridge failed: %v\n--- gobind_bridge.go ---\n%s", err, files["gobind_bridge.go"])
	}
}

func addBridgeCheckStubs(t *testing.T, fset *token.FileSet, imp *mapImporter, initPkgs []string) {
	t.Helper()
	imp.pkgs["unsafe"] = types.Unsafe

	stubs := map[string]string{
		"C": `package C
import "unsafe"
type (
	C_int8_t    int8
	C_int32_t   int32
	C_int64_t   int64
	C_float     float32
	C_double    float64
	C_size_t    uint
	C_uintptr_t uintptr
)
func C_malloc(C_size_t) unsafe.Pointer { return nil }
func C_free(unsafe.Pointer) {}
func C_gobind_int64_to_ptr(C_int64_t) unsafe.Pointer { return nil }
func C_gobind_ptr_to_int64(unsafe.Pointer) C_int64_t { return 0 }
func C_gobind_call_go_done(C_uintptr_t, C_int64_t, C_int32_t, unsafe.Pointer, C_int32_t) {}
func C_gobind_call_cancel_kt(C_uintptr_t, C_int64_t) {}
func C_gobind_call_drop_kt(C_uintptr_t, C_int64_t) {}
func C_gobind_call_invoke_kt_sync(C_uintptr_t, C_int32_t, C_int64_t, unsafe.Pointer, C_int32_t, *C_int64_t) {}
func C_gobind_call_invoke_kt_async(C_uintptr_t, C_int64_t, C_int32_t, C_int64_t, unsafe.Pointer, C_int32_t, *C_int64_t) C_int32_t { return 0 }
`,
		"encoding/binary": `package binary
type bigEndian struct{}
var BigEndian bigEndian
func (bigEndian) AppendUint32(b []byte, v uint32) []byte { return b }
func (bigEndian) AppendUint64(b []byte, v uint64) []byte { return b }
func (bigEndian) Uint32([]byte) uint32 { return 0 }
func (bigEndian) Uint64([]byte) uint64 { return 0 }
`,
		"errors": `package errors
func New(string) error { return nil }
func Is(error, error) bool { return false }
`,
		"fmt": `package fmt
func Sprintf(string, ...any) string { return "" }
func Errorf(string, ...any) error { return nil }
`,
		"math": `package math
func Float32bits(float32) uint32 { return 0 }
func Float32frombits(uint32) float32 { return 0 }
func Float64bits(float64) uint64 { return 0 }
func Float64frombits(uint64) float64 { return 0 }
`,
		"runtime": `package runtime
type Cleanup struct{}
func AddCleanup[T, S any](*T, func(S), S) Cleanup { return Cleanup{} }
func KeepAlive(any) {}
`,
		"sync/atomic": `package atomic
type Int64 struct{}
func (*Int64) Add(int64) int64 { return 0 }
type Uintptr struct{}
func (*Uintptr) Load() uintptr { return 0 }
func (*Uintptr) Store(uintptr) {}
`,
		"sync": `package sync
type Mutex struct{}
func (*Mutex) Lock() {}
func (*Mutex) Unlock() {}
type RWMutex struct{}
func (*RWMutex) Lock() {}
func (*RWMutex) Unlock() {}
func (*RWMutex) RLock() {}
func (*RWMutex) RUnlock() {}
`,
	}

	for _, p := range initPkgs {
		if p != "" {
			stubs[p] = "package initpkg\n"
		}
	}

	for impPath, src := range stubs {
		if impPath != "sync" {
			if _, exists := imp.pkgs[impPath]; exists {
				continue
			}
		}
		f, err := parser.ParseFile(fset, impPath+".go", src, 0)
		if err != nil {
			t.Fatalf("parse bridge stub %s: %v", impPath, err)
		}
		pkg, err := (&types.Config{Importer: imp}).Check(impPath, fset, []*ast.File{f}, nil)
		if err != nil {
			t.Fatalf("typecheck bridge stub %s: %v", impPath, err)
		}
		imp.pkgs[impPath] = pkg
	}
}
