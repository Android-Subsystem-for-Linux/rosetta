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

func addBridgeCheckStubs(
	t *testing.T,
	fset *token.FileSet,
	imp *mapImporter,
	rtGoPkg string,
	initPkgs []string,
) {
	t.Helper()
	imp.pkgs["unsafe"] = types.Unsafe

	stubs := []struct {
		path string
		src  string
	}{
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
		{
			path: rtGoPkg,
			src:  syntheticGobindRTStub,
		},
	}

	for _, p := range initPkgs {
		if p != "" {
			stubs = append(stubs, struct {
				path string
				src  string
			}{path: p, src: "package initpkg\n"})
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

func InitCallbacks(doneFn, cancelFn, dropFn, syncFn, asyncFn unsafe.Pointer) {}
func Free(ptr unsafe.Pointer) {}
func Alloc(size int32) unsafe.Pointer { return nil }
func SliceFromC(ptr unsafe.Pointer, n int32) []byte { return nil }
func DirectSlice(ptr unsafe.Pointer, n int32) []byte { return nil }
func NonNilBytes(b []byte) []byte { return b }
func WriteFrameScalar(frame unsafe.Pointer, val int64) int32 { return 0 }
func WriteFrameBytes(frame unsafe.Pointer, status int32, data []byte) int32 { return status }
func WriteFrameString(frame unsafe.Pointer, status int32, s string) int32 { return status }
func WriteFrameErr(frame unsafe.Pointer, status int32, msg string) int32 { return status }
func RecoverFrame(frame unsafe.Pointer, statusOut *int32) {}
func AllocErrBlock(msg string) unsafe.Pointer { return nil }
func RecoverAsyncStart(errPtrOut *unsafe.Pointer) {}
func SendGoDone(callID int64, status int32, scalar int64, data []byte) {}
func SendGoDoneString(callID int64, status int32, s string) {}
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
