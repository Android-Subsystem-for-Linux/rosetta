//go:build linux || android

package v4l2

import (
	"encoding/binary"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/usermem"
)

func alignUp(v, align uint32) uint32 {
	if align <= 1 {
		return v
	}
	rem := v % align
	if rem == 0 {
		return v
	}
	return v + (align - rem)
}

func alignDown(v, align uint32) uint32 {
	if align <= 1 {
		return v
	}
	return v - (v % align)
}

func clampDims(w, h, maxW, maxH uint32) (uint32, uint32) {
	return clampAlignDims(w, h, 16, maxW, 2, 16, maxH, 2)
}

func clampAlignDims(w, h, minW, maxW, alignW, minH, maxH, alignH uint32) (uint32, uint32) {
	alignW = max(alignW, 2)
	alignH = max(alignH, 2)
	minW = alignUp(max(minW, 16), alignW)
	minH = alignUp(max(minH, 16), alignH)
	if maxW < minW {
		maxW = 3840
	}
	if maxH < minH {
		maxH = 2160
	}
	maxW = alignDown(min(maxW, maxVideoWidth), alignW)
	maxH = alignDown(min(maxH, maxVideoHeight), alignH)
	maxW = max(maxW, minW)
	maxH = max(maxH, minH)
	if w == 0 {
		w = min(max(1920, minW), maxW)
	}
	if h == 0 {
		h = min(max(1080, minH), maxH)
	}
	w = alignUp(min(max(w, minW), maxW), alignW)
	h = alignUp(min(max(h, minH), maxH), alignH)
	return min(w, maxW), min(h, maxH)
}

func encodeQueryCap(ctx context.Context, io usermem.IO, addr hostarch.Addr, driver, card, bus string, deviceCaps uint32) error {
	var buf [sizeCapability]byte
	copy(buf[0:15], driver)
	copy(buf[16:47], card)
	copy(buf[48:79], bus)
	put32(buf[:], 80, v4l2KernelVersion)
	put32(buf[:], 84, deviceCaps|v4l2CapDeviceCaps)
	put32(buf[:], 88, deviceCaps)
	return copyOutStruct(ctx, io, addr, buf[:])
}

func encodePixFmt(buf []byte, bufType, w, h, fourcc, bpl, sizeImage uint32, c v4l2Color) {
	clear(buf[offFormatFmt:])
	put32(buf, 0, bufType)
	if isMplaneType(bufType) {
		put32(buf, offFormatFmt+0, w)
		put32(buf, offFormatFmt+4, h)
		put32(buf, offFormatFmt+8, fourcc)
		put32(buf, offFormatFmt+12, v4l2FieldNone)
		put32(buf, offFormatFmt+16, c.colorspace)
		if fourcc == pixFmtNV12M {
			ySize := bpl * h
			uvBpl := ((w + 1) / 2) * 2
			uvSize := uvBpl * ((h + 1) / 2)
			put32(buf, offFormatFmt+offMplanePlaneFmt+0, ySize)
			put32(buf, offFormatFmt+offMplanePlaneFmt+4, bpl)
			put32(buf, offFormatFmt+offMplanePlaneFmt+sizePlanePixFormat+0, uvSize)
			put32(buf, offFormatFmt+offMplanePlaneFmt+sizePlanePixFormat+4, uvBpl)
			buf[offFormatFmt+offMplaneNumPlanes] = 2
		} else {
			put32(buf, offFormatFmt+offMplanePlaneFmt+0, sizeImage)
			put32(buf, offFormatFmt+offMplanePlaneFmt+4, bpl)
			buf[offFormatFmt+offMplaneNumPlanes] = 1
		}
		buf[offFormatFmt+offMplaneYcbcrEnc] = c.ycbcrEnc
		buf[offFormatFmt+offMplaneQuantization] = c.quantization
		buf[offFormatFmt+offMplaneXferFunc] = c.xferFunc
		return
	}
	put32(buf, offFormatFmt+0, w)
	put32(buf, offFormatFmt+4, h)
	put32(buf, offFormatFmt+8, fourcc)
	put32(buf, offFormatFmt+12, v4l2FieldNone)
	put32(buf, offFormatFmt+16, bpl)
	put32(buf, offFormatFmt+20, sizeImage)
	put32(buf, offFormatFmt+24, c.colorspace)
	put32(buf, offFormatFmt+36, uint32(c.ycbcrEnc))
	put32(buf, offFormatFmt+40, uint32(c.quantization))
	put32(buf, offFormatFmt+44, uint32(c.xferFunc))
}

func encodeStreamParm(buf []byte, bufType, tpfNum, tpfDen uint32) {
	clear(buf[4:])
	put32(buf, 0, bufType)
	put32(buf, 4, v4l2CapTimePerFrame)
	put32(buf, 12, tpfNum)
	put32(buf, 16, tpfDen)
}

func discreteRatesForMaxFPS(maxFPS uint32) []uint32 {
	if maxFPS == 0 {
		return []uint32{30}
	}
	out := []uint32{maxFPS}
	for _, std := range []uint32{60, 30, 15} {
		if std < maxFPS {
			out = append(out, std)
		}
	}
	return out
}

type bufferPlaneData struct {
	bytesUsed  uint32
	length     uint32
	memOrFD    uint32
	dataOffset uint32
}

func readBufferPlanes(ctx context.Context, io usermem.IO, buf []byte, bufType uint32) ([]bufferPlaneData, error) {
	if !isMplaneType(bufType) {
		return []bufferPlaneData{{
			bytesUsed: u32At(buf, offBufBytesUsed),
			length:    u32At(buf, offBufLength),
			memOrFD:   u32At(buf, offBufM),
		}}, nil
	}
	numPlanes := u32At(buf, offBufLength)
	planesPtr := hostarch.Addr(u64At(buf, offBufM))
	if numPlanes == 0 || numPlanes > 8 || planesPtr == 0 {
		return nil, linuxerr.EINVAL
	}
	count := min(numPlanes, 2)
	planes := make([]bufferPlaneData, count)
	for i := range count {
		var p [sizePlane]byte
		if err := copyInStruct(ctx, io, planesPtr+hostarch.Addr(i*sizePlane), p[:]); err != nil {
			return nil, err
		}
		planes[i] = bufferPlaneData{
			bytesUsed:  u32At(p[:], 0),
			length:     u32At(p[:], 4),
			memOrFD:    u32At(p[:], offPlaneM),
			dataOffset: u32At(p[:], offPlaneDataOff),
		}
	}
	return planes, nil
}

func writeBufferOutPlanes(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, memory, flags uint32, ptsUs int64, seq uint32,
	planes []bufferPlaneData,
) error {
	put32(buf, offBufFlags, flags)
	put32(buf, offBufField, v4l2FieldNone)
	tvSec := ptsUs / 1_000_000
	tvUsec := ptsUs % 1_000_000
	if tvUsec < 0 {
		tvSec--
		tvUsec += 1_000_000
	}
	putI64(buf, offBufTimestamp, tvSec)
	putI64(buf, offBufTimestamp+8, tvUsec)
	put32(buf, offBufSequence, seq)
	put32(buf, offBufMemory, memory)

	if isMplaneType(bufType) {
		numPlanes := u32At(buf, offBufLength)
		planesPtr := hostarch.Addr(u64At(buf, offBufM))
		if numPlanes == 0 || numPlanes > 8 || planesPtr == 0 {
			return linuxerr.EINVAL
		}
		outCount := min(uint32(len(planes)), numPlanes)
		for i := range outCount {
			var p [sizePlane]byte
			put32(p[:], 0, planes[i].bytesUsed)
			put32(p[:], 4, planes[i].length)
			put32(p[:], offPlaneM, planes[i].memOrFD)
			put32(p[:], offPlaneDataOff, planes[i].dataOffset)
			if err := copyOutStruct(ctx, io, planesPtr+hostarch.Addr(i*sizePlane), p[:]); err != nil {
				return err
			}
		}
		put32(buf, offBufLength, outCount)
	} else {
		p0 := planes[0]
		put32(buf, offBufBytesUsed, p0.bytesUsed)
		put32(buf, offBufM, p0.memOrFD)
		put32(buf, offBufLength, p0.length)
	}
	return copyOutStruct(ctx, io, addr, buf)
}

func writeBufferOut(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, bytesUsed, length, mmapOffset, flags uint32, ptsUs int64, seq uint32,
) error {
	return writeBufferOutPlanes(ctx, io, addr, buf, bufType, v4l2MemoryMmap, flags, ptsUs, seq, []bufferPlaneData{{
		bytesUsed: bytesUsed,
		length:    length,
		memOrFD:   mmapOffset,
	}})
}

func slotStateFlags(tsFlag uint32, mapped, queued, done bool) uint32 {
	flags := tsFlag
	if mapped {
		flags |= v4l2BufFlagMapped
	}
	if queued {
		flags |= v4l2BufFlagQueued
	}
	if done {
		flags |= v4l2BufFlagDone
	}
	return flags
}

func copyInStruct(ctx context.Context, io usermem.IO, addr hostarch.Addr, dst []byte) error {
	return hostdev.CopyInStruct(ctx, io, addr, dst, len(dst))
}

func copyOutStruct(ctx context.Context, io usermem.IO, addr hostarch.Addr, src []byte) error {
	return hostdev.CopyOutStruct(ctx, io, addr, src, len(src))
}

func u32At(b []byte, off int) uint32    { return binary.LittleEndian.Uint32(b[off : off+4]) }
func u64At(b []byte, off int) uint64    { return binary.LittleEndian.Uint64(b[off : off+8]) }
func i64At(b []byte, off int) int64     { return int64(binary.LittleEndian.Uint64(b[off : off+8])) }
func put32(b []byte, off int, v uint32) { binary.LittleEndian.PutUint32(b[off:off+4], v) }
func put64(b []byte, off int, v uint64) { binary.LittleEndian.PutUint64(b[off:off+8], v) }
func putI64(b []byte, off int, v int64) { binary.LittleEndian.PutUint64(b[off:off+8], uint64(v)) }

func pageRoundUp(size uint64) (uint64, bool) { return hostdev.PageRoundUp(size) }

func errnoToError(status int32) error {
	if status >= 0 {
		return nil
	}
	return unix.Errno(-status)
}
