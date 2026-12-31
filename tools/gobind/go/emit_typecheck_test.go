package main

import (
	"go/ast"
	"go/parser"
	"go/token"
	"go/types"
	"os"
	"path"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"testing"

	irpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/gobind"
)

func typeCheckEmittedBridge(
	t *testing.T,
	fset *token.FileSet,
	imp *mapImporter,
	rtGoPkg string,
	initPkgs []string,
	files map[string]string,
) {
	t.Helper()
	addBridgeCheckStubs(t, fset, imp, rtGoPkg, initPkgs)

	var astFiles []*ast.File
	for _, name := range []string{"gobind_main.go", "gobind_bridge.go"} {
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
		t.Fatalf(
			"typecheck generated bridge failed: %v\n--- gobind_main.go ---\n%s\n--- gobind_bridge.go ---\n%s",
			err,
			files["gobind_main.go"],
			files["gobind_bridge.go"],
		)
	}
}

type bridgeStubSpec struct {
	path string
	src  string
}

var bridgeStdStubs = []bridgeStubSpec{
	{
		path: "C",
		src: `package C
type (
	C_int8_t  int8
	C_int32_t int32
	C_int64_t int64
	C_float   float32
	C_double  float64
)
`,
	},
	{
		path: "errors",
		src: `package errors
func New(string) error { return nil }
func Is(error, error) bool { return false }
`,
	},
	{
		path: "fmt",
		src: `package fmt
func Sprintf(string, ...any) string { return "" }
func Errorf(string, ...any) error { return nil }
`,
	},
	{
		path: "math",
		src: `package math
func Float32bits(float32) uint32 { return 0 }
func Float32frombits(uint32) float32 { return 0 }
func Float64bits(float64) uint64 { return 0 }
func Float64frombits(uint64) float64 { return 0 }
`,
	},
	{
		path: "runtime",
		src: `package runtime
type Cleanup struct{}
func AddCleanup[T, S any](*T, func(S), S) Cleanup { return Cleanup{} }
func KeepAlive(any) {}
`,
	},
}

func addBridgeCheckStubs(
	t *testing.T,
	fset *token.FileSet,
	imp *mapImporter,
	rtGoPkg string,
	initPkgs []string,
) {
	t.Helper()
	imp.pkgs["unsafe"] = types.Unsafe

	stubs := slices.Clone(bridgeStdStubs)
	stubs = append(stubs, bridgeStubSpec{path: rtGoPkg, src: syntheticGobindRTStub})
	for _, p := range initPkgs {
		if p != "" {
			stubs = append(stubs, bridgeStubSpec{path: p, src: "package initpkg\n"})
		}
	}

	for _, st := range stubs {
		if _, exists := imp.pkgs[st.path]; exists {
			continue
		}
		f, err := parser.ParseFile(fset, st.path+".go", st.src, 0)
		if err != nil {
			t.Fatalf("parse bridge stub %s: %v", st.path, err)
		}
		pkg, err := (&types.Config{Importer: imp}).Check(st.path, fset, []*ast.File{f}, nil)
		if err != nil {
			t.Fatalf("typecheck bridge stub %s: %v", st.path, err)
		}
		imp.pkgs[st.path] = pkg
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

func findFuncID(t *testing.T, mod *irpb.Module, pkgName, funcName string) uint32 {
	t.Helper()
	for _, pkg := range mod.Packages {
		if pkg.GoName != pkgName {
			continue
		}
		for _, fn := range pkg.Functions {
			if fn.GoName == funcName {
				return fn.MethodId
			}
		}
	}
	t.Fatalf("function %s.%s not found", pkgName, funcName)
	return 0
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

const syntheticGobindRTStub = `package gobindrt

import (
	"context"
	"unsafe"
)

const (
	StatusOK        int32 = 0
	StatusError     int32 = 1
	StatusCanceled  int32 = 2
	FrameSize       int   = 4096
	FrameHeaderSize int   = 16
	FrameInlineCap  int   = 4080
)

type CbResult struct {
	Status int32
	Scalar int64
	Data   []byte
}

type Writer struct{}
type Reader struct{}

func InitEvents() int32 { return 0 }
func DrainEvents(buf unsafe.Pointer, capBytes int32, ackPins unsafe.Pointer, ackCount int32) int32 {
	return 0
}
func ShutdownEvents() {}
func ReleasePin(pinID int64) {}
func Free(ptr unsafe.Pointer) {}
func Alloc(size int32) unsafe.Pointer { return nil }
func SliceFromC(ptr unsafe.Pointer, n int32) []byte { return nil }
func DirectSlice(ptr unsafe.Pointer, n int32) []byte { return nil }
func NonNilBytes(b []byte) []byte { return b }
func PinOwnedReturn(data []byte, borrowed ...[]byte) (int64, uintptr, int32) { return 0, 0, 0 }
func WriteFrameOwned(frame unsafe.Pointer, pinID int64, addr uintptr, length int32) int32 {
	return StatusOK
}
func WriteFrameScalar(frame unsafe.Pointer, val int64) int32 { return 0 }
func WriteFrameBytes(frame unsafe.Pointer, status int32, data []byte) int32 { return status }
func WriteFrameString(frame unsafe.Pointer, status int32, s string) int32 { return status }
func WriteFrameErr(frame unsafe.Pointer, status int32, msg string) int32 { return status }
func RecoverFrame(frame unsafe.Pointer, statusOut *int32) {}
func AllocErrBlock(msg string) unsafe.Pointer { return nil }
func RecoverAsyncStart(errPtrOut *unsafe.Pointer) {}
func SendGoDone(callID int64, status int32, scalar int64, data []byte) {}
func SendGoDoneString(callID int64, status int32, s string) {}
func SendGoDoneOwned(callID int64, data []byte, borrowed ...[]byte) {}
func CancelKotlin(cbID int64) {}
func DropKotlinHandle(handle int64) {}
func InvokeKotlinSyncScalar(methodID int32, handle int64, arg0 int64, argsPtr unsafe.Pointer, argsLen int32) (int32, int64, string) {
	return 0, 0, ""
}
func InvokeKotlinSyncBytes(methodID int32, handle int64, arg0 int64, argsPtr unsafe.Pointer, argsLen int32) (int32, []byte) {
	return 0, nil
}
func InvokeKotlinSyncString(methodID int32, handle int64, arg0 int64, argsPtr unsafe.Pointer, argsLen int32) (int32, string) {
	return 0, ""
}
func InvokeKotlinAsync(cbID int64, methodID int32, handle int64, arg0 int64, argsPtr unsafe.Pointer, argsLen int32) error {
	return nil
}

func PutHandle(v any) int64 { return 0 }
func GetHandle(id int64) (any, bool) { return nil, false }
func TakeHandle(id int64) (any, bool) { return nil, false }
func ReleaseHandle(handle int64) {}
func CloneHandle(handle int64) int64 { return 0 }
func RegisterCancel(callID int64, cancel context.CancelFunc) {}
func RemoveCancel(callID int64) {}
func CancelGoCall(callID int64) {}
func RegisterCb() (int64, chan CbResult) { return 0, nil }
func RemoveCb(cbID int64) {}
func CompleteKotlinCall(cbID int64, status int32, scalar int64, dataPtr unsafe.Pointer, dataLen int32) {}

func NewFrameWriter(frame unsafe.Pointer) Writer { return Writer{} }
func AcquireWriter() (*Writer, func()) { return &Writer{}, func() {} }
func (*Writer) FinishFrame(frame unsafe.Pointer, status int32) int32 { return status }
func (*Writer) Bytes() []byte { return nil }
func (*Writer) Ptr() unsafe.Pointer { return nil }
func (*Writer) Len() int32 { return 0 }
func (*Writer) WriteBool(bool) {}
func (*Writer) WriteInt32(int32) {}
func (*Writer) WriteUint32(uint32) {}
func (*Writer) WriteInt64(int64) {}
func (*Writer) WriteUint64(uint64) {}
func (*Writer) WriteFloat32(float32) {}
func (*Writer) WriteFloat64(float64) {}
func (*Writer) WriteString(string) {}
func (*Writer) WriteBytes([]byte) {}

func NewReader(buf []byte) Reader { return Reader{} }
func (*Reader) ReadBool() (bool, error) { return false, nil }
func (*Reader) ReadInt32() (int32, error) { return 0, nil }
func (*Reader) ReadUint32() (uint32, error) { return 0, nil }
func (*Reader) ReadInt64() (int64, error) { return 0, nil }
func (*Reader) ReadUint64() (uint64, error) { return 0, nil }
func (*Reader) ReadFloat32() (float32, error) { return 0, nil }
func (*Reader) ReadFloat64() (float64, error) { return 0, nil }
func (*Reader) ReadString() (string, error) { return "", nil }
func (*Reader) ReadBytes() ([]byte, error) { return nil, nil }
func (*Reader) Remaining() int { return 0 }
func (*Reader) ReadSliceLen() (int, error) { return 0, nil }
`
