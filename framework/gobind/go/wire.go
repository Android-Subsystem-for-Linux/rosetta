package gobindrt

import (
	"encoding/binary"
	"fmt"
	"math"
	"unsafe"
)

// Writer encodes gobind wire values in native endianness into either a call frame's
// inline region, a pooled buffer, or a Go heap slice on overflow.
type Writer struct {
	buf        []byte
	inlineBase unsafe.Pointer
}

// NewFrameWriter creates a Writer backed directly by frame's 4080-byte inline payload region.
func NewFrameWriter(frame unsafe.Pointer) Writer {
	inlineBase := unsafe.Add(frame, FrameHeaderSize)
	return Writer{
		buf:        unsafe.Slice((*byte)(inlineBase), FrameInlineCap)[:0],
		inlineBase: inlineBase,
	}
}

// AcquireWriter borrows a pooled 4 KiB noscan buffer for wire encoding and returns
// a release callback that clears the frame header and returns the buffer to the pool.
func AcquireWriter() (*Writer, func()) {
	p := acquireFrame()
	w := Writer{buf: p[:0]}
	return &w, func() { releaseFrame(p) }
}

// FinishFrame commits the encoded bytes into frame and returns status.
// Payloads that remained in the inline region avoid C.malloc and copying.
func (w *Writer) FinishFrame(frame unsafe.Pointer, status int32) int32 {
	n := len(w.buf)
	if n == 0 {
		writeFrameHeader(frame, 0, nil)
		return status
	}
	if w.inlineBase != nil && n <= FrameInlineCap && unsafe.Pointer(unsafe.SliceData(w.buf)) == w.inlineBase {
		writeFrameHeader(frame, int64(n), nil)
		return status
	}
	return WriteFrameBytes(frame, status, w.buf)
}

// Bytes returns the encoded byte slice.
func (w *Writer) Bytes() []byte {
	return w.buf
}

// Ptr returns a pointer to the first encoded byte, or nil when empty.
func (w *Writer) Ptr() unsafe.Pointer {
	if len(w.buf) == 0 {
		return nil
	}
	return unsafe.Pointer(unsafe.SliceData(w.buf))
}

func checkedLen32(n int) int32 {
	if n > math.MaxInt32 {
		panic(fmt.Sprintf("gobind: payload length %d exceeds int32 max", n))
	}
	return int32(n)
}

// Len returns the number of encoded bytes.
func (w *Writer) Len() int32 {
	return checkedLen32(len(w.buf))
}

// WriteBool appends a 1-byte boolean.
func (w *Writer) WriteBool(v bool) {
	if v {
		w.buf = append(w.buf, 1)
		return
	}
	w.buf = append(w.buf, 0)
}

// WriteInt32 appends a native-endian int32.
func (w *Writer) WriteInt32(v int32) {
	w.buf = binary.NativeEndian.AppendUint32(w.buf, uint32(v))
}

// WriteUint32 appends a native-endian uint32.
func (w *Writer) WriteUint32(v uint32) {
	w.buf = binary.NativeEndian.AppendUint32(w.buf, v)
}

// WriteInt64 appends a native-endian int64.
func (w *Writer) WriteInt64(v int64) {
	w.buf = binary.NativeEndian.AppendUint64(w.buf, uint64(v))
}

// WriteUint64 appends a native-endian uint64.
func (w *Writer) WriteUint64(v uint64) {
	w.buf = binary.NativeEndian.AppendUint64(w.buf, v)
}

// WriteFloat32 appends an IEEE 754 float32 in native endianness.
func (w *Writer) WriteFloat32(v float32) {
	w.buf = binary.NativeEndian.AppendUint32(w.buf, math.Float32bits(v))
}

// WriteFloat64 appends an IEEE 754 float64 in native endianness.
func (w *Writer) WriteFloat64(v float64) {
	w.buf = binary.NativeEndian.AppendUint64(w.buf, math.Float64bits(v))
}

// WriteString appends a length-prefixed UTF-8 string without allocating a temporary []byte.
func (w *Writer) WriteString(v string) {
	w.WriteInt32(checkedLen32(len(v)))
	w.buf = append(w.buf, v...)
}

// WriteBytes appends a length-prefixed byte slice.
func (w *Writer) WriteBytes(v []byte) {
	w.WriteInt32(checkedLen32(len(v)))
	w.buf = append(w.buf, v...)
}

// Reader decodes gobind wire values encoded in native endianness.
type Reader struct {
	buf []byte
	off int
}

// NewReader creates a Reader over buf.
func NewReader(buf []byte) Reader {
	return Reader{buf: buf}
}

// Remaining returns the number of unread bytes left in the buffer.
func (r *Reader) Remaining() int {
	return len(r.buf) - r.off
}

// ReadSliceLen reads a non-negative 32-bit slice length prefix.
func (r *Reader) ReadSliceLen() (int, error) {
	n32, err := r.ReadInt32()
	if err != nil {
		return 0, err
	}
	if n32 < 0 {
		return 0, fmt.Errorf("gobind: negative slice length %d", n32)
	}
	return int(n32), nil
}

// ReadBool reads a 1-byte boolean.
func (r *Reader) ReadBool() (bool, error) {
	if len(r.buf)-r.off < 1 {
		return false, fmt.Errorf("gobind: truncated bool (need 1 byte, remaining %d)", len(r.buf)-r.off)
	}
	v := r.buf[r.off] != 0
	r.off++
	return v, nil
}

// ReadInt32 reads a native-endian int32.
func (r *Reader) ReadInt32() (int32, error) {
	if len(r.buf)-r.off < 4 {
		return 0, fmt.Errorf("gobind: truncated int32 (need 4 bytes, remaining %d)", len(r.buf)-r.off)
	}
	v := int32(binary.NativeEndian.Uint32(r.buf[r.off : r.off+4]))
	r.off += 4
	return v, nil
}

// ReadUint32 reads a native-endian uint32.
func (r *Reader) ReadUint32() (uint32, error) {
	if len(r.buf)-r.off < 4 {
		return 0, fmt.Errorf("gobind: truncated uint32 (need 4 bytes, remaining %d)", len(r.buf)-r.off)
	}
	v := binary.NativeEndian.Uint32(r.buf[r.off : r.off+4])
	r.off += 4
	return v, nil
}

// ReadInt64 reads a native-endian int64.
func (r *Reader) ReadInt64() (int64, error) {
	if len(r.buf)-r.off < 8 {
		return 0, fmt.Errorf("gobind: truncated int64 (need 8 bytes, remaining %d)", len(r.buf)-r.off)
	}
	v := int64(binary.NativeEndian.Uint64(r.buf[r.off : r.off+8]))
	r.off += 8
	return v, nil
}

// ReadUint64 reads a native-endian uint64.
func (r *Reader) ReadUint64() (uint64, error) {
	if len(r.buf)-r.off < 8 {
		return 0, fmt.Errorf("gobind: truncated uint64 (need 8 bytes, remaining %d)", len(r.buf)-r.off)
	}
	v := binary.NativeEndian.Uint64(r.buf[r.off : r.off+8])
	r.off += 8
	return v, nil
}

// ReadFloat32 reads an IEEE 754 float32 in native endianness.
func (r *Reader) ReadFloat32() (float32, error) {
	u, err := r.ReadUint32()
	if err != nil {
		return 0, err
	}
	return math.Float32frombits(u), nil
}

// ReadFloat64 reads an IEEE 754 float64 in native endianness.
func (r *Reader) ReadFloat64() (float64, error) {
	u, err := r.ReadUint64()
	if err != nil {
		return 0, err
	}
	return math.Float64frombits(u), nil
}

// ReadString reads a length-prefixed UTF-8 string.
func (r *Reader) ReadString() (string, error) {
	n32, err := r.ReadInt32()
	if err != nil {
		return "", err
	}
	if n32 < 0 || int(n32) > len(r.buf)-r.off {
		return "", fmt.Errorf("gobind: truncated string (len=%d, remaining=%d)", n32, len(r.buf)-r.off)
	}
	n := int(n32)
	s := string(r.buf[r.off : r.off+n])
	r.off += n
	return s, nil
}

// ReadBytes reads a length-prefixed byte slice into an owned non-nil slice.
func (r *Reader) ReadBytes() ([]byte, error) {
	n32, err := r.ReadInt32()
	if err != nil {
		return nil, err
	}
	if n32 < 0 || int(n32) > len(r.buf)-r.off {
		return nil, fmt.Errorf("gobind: truncated bytes (len=%d, remaining=%d)", n32, len(r.buf)-r.off)
	}
	n := int(n32)
	if n == 0 {
		return []byte{}, nil
	}
	out := make([]byte, n)
	copy(out, r.buf[r.off:r.off+n])
	r.off += n
	return out, nil
}
