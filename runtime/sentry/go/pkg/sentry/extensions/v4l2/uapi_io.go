//go:build linux || android

package v4l2

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/usermem"
)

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
	minW = uint32(hostdev.AlignUp(uint64(max(minW, 16)), uint64(alignW)))
	minH = uint32(hostdev.AlignUp(uint64(max(minH, 16)), uint64(alignH)))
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
	w = uint32(hostdev.AlignUp(uint64(min(max(w, minW), maxW)), uint64(alignW)))
	h = uint32(hostdev.AlignUp(uint64(min(max(h, minH), maxH)), uint64(alignH)))
	return min(w, maxW), min(h, maxH)
}

func encodeQueryCap(ctx context.Context, io usermem.IO, addr hostarch.Addr, driver, card, bus string, deviceCaps uint32) error {
	var buf [sizeCapability]byte
	copy(buf[0:15], driver)
	copy(buf[16:47], card)
	copy(buf[48:79], bus)
	hostdev.Put32(buf[:], 80, v4l2KernelVersion)
	hostdev.Put32(buf[:], 84, deviceCaps|v4l2CapDeviceCaps)
	hostdev.Put32(buf[:], 88, deviceCaps)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func encodePixFmt(buf []byte, bufType, w, h, fourcc, bpl, sizeImage uint32, c v4l2Color) {
	clear(buf[offFormatFmt:])
	hostdev.Put32(buf, 0, bufType)
	if isMplaneType(bufType) {
		hostdev.Put32(buf, offFormatFmt+0, w)
		hostdev.Put32(buf, offFormatFmt+4, h)
		hostdev.Put32(buf, offFormatFmt+8, fourcc)
		hostdev.Put32(buf, offFormatFmt+12, v4l2FieldNone)
		hostdev.Put32(buf, offFormatFmt+16, c.colorspace)
		if fourcc == pixFmtNV12M {
			ySize := bpl * h
			uvBpl := ((w + 1) / 2) * 2
			uvSize := uvBpl * ((h + 1) / 2)
			hostdev.Put32(buf, offFormatFmt+offMplanePlaneFmt+0, ySize)
			hostdev.Put32(buf, offFormatFmt+offMplanePlaneFmt+4, bpl)
			hostdev.Put32(buf, offFormatFmt+offMplanePlaneFmt+sizePlanePixFormat+0, uvSize)
			hostdev.Put32(buf, offFormatFmt+offMplanePlaneFmt+sizePlanePixFormat+4, uvBpl)
			buf[offFormatFmt+offMplaneNumPlanes] = 2
		} else {
			hostdev.Put32(buf, offFormatFmt+offMplanePlaneFmt+0, sizeImage)
			hostdev.Put32(buf, offFormatFmt+offMplanePlaneFmt+4, bpl)
			buf[offFormatFmt+offMplaneNumPlanes] = 1
		}
		buf[offFormatFmt+offMplaneYcbcrEnc] = c.ycbcrEnc
		buf[offFormatFmt+offMplaneQuantization] = c.quantization
		buf[offFormatFmt+offMplaneXferFunc] = c.xferFunc
		return
	}
	hostdev.Put32(buf, offFormatFmt+0, w)
	hostdev.Put32(buf, offFormatFmt+4, h)
	hostdev.Put32(buf, offFormatFmt+8, fourcc)
	hostdev.Put32(buf, offFormatFmt+12, v4l2FieldNone)
	hostdev.Put32(buf, offFormatFmt+16, bpl)
	hostdev.Put32(buf, offFormatFmt+20, sizeImage)
	hostdev.Put32(buf, offFormatFmt+24, c.colorspace)
	hostdev.Put32(buf, offFormatFmt+36, uint32(c.ycbcrEnc))
	hostdev.Put32(buf, offFormatFmt+40, uint32(c.quantization))
	hostdev.Put32(buf, offFormatFmt+44, uint32(c.xferFunc))
}

func encodeStreamParm(buf []byte, bufType, tpfNum, tpfDen uint32) {
	clear(buf[4:])
	hostdev.Put32(buf, 0, bufType)
	hostdev.Put32(buf, 4, v4l2CapTimePerFrame)
	hostdev.Put32(buf, 12, tpfNum)
	hostdev.Put32(buf, 16, tpfDen)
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
			bytesUsed: hostdev.U32At(buf, offBufBytesUsed),
			length:    hostdev.U32At(buf, offBufLength),
			memOrFD:   hostdev.U32At(buf, offBufM),
		}}, nil
	}
	numPlanes := hostdev.U32At(buf, offBufLength)
	planesPtr := hostarch.Addr(hostdev.U64At(buf, offBufM))
	if numPlanes == 0 || numPlanes > 8 || planesPtr == 0 {
		return nil, linuxerr.EINVAL
	}
	count := min(numPlanes, 2)
	planes := make([]bufferPlaneData, count)
	for i := range count {
		var p [sizePlane]byte
		if err := hostdev.CopyInStruct(ctx, io, planesPtr+hostarch.Addr(i*sizePlane), p[:], len(p)); err != nil {
			return nil, err
		}
		planes[i] = bufferPlaneData{
			bytesUsed:  hostdev.U32At(p[:], 0),
			length:     hostdev.U32At(p[:], 4),
			memOrFD:    hostdev.U32At(p[:], offPlaneM),
			dataOffset: hostdev.U32At(p[:], offPlaneDataOff),
		}
	}
	return planes, nil
}

func writeBufferOutPlanes(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, memory, flags uint32, ptsUs int64, seq uint32,
	planes []bufferPlaneData,
) error {
	hostdev.Put32(buf, offBufFlags, flags)
	hostdev.Put32(buf, offBufField, v4l2FieldNone)
	tvSec := ptsUs / 1_000_000
	tvUsec := ptsUs % 1_000_000
	if tvUsec < 0 {
		tvSec--
		tvUsec += 1_000_000
	}
	hostdev.PutI64(buf, offBufTimestamp, tvSec)
	hostdev.PutI64(buf, offBufTimestamp+8, tvUsec)
	hostdev.Put32(buf, offBufSequence, seq)
	hostdev.Put32(buf, offBufMemory, memory)

	if isMplaneType(bufType) {
		numPlanes := hostdev.U32At(buf, offBufLength)
		planesPtr := hostarch.Addr(hostdev.U64At(buf, offBufM))
		if numPlanes == 0 || numPlanes > 8 || planesPtr == 0 {
			return linuxerr.EINVAL
		}
		outCount := min(uint32(len(planes)), numPlanes)
		for i := range outCount {
			var p [sizePlane]byte
			hostdev.Put32(p[:], 0, planes[i].bytesUsed)
			hostdev.Put32(p[:], 4, planes[i].length)
			hostdev.Put32(p[:], offPlaneM, planes[i].memOrFD)
			hostdev.Put32(p[:], offPlaneDataOff, planes[i].dataOffset)
			if err := hostdev.CopyOutStruct(ctx, io, planesPtr+hostarch.Addr(i*sizePlane), p[:], len(p)); err != nil {
				return err
			}
		}
		hostdev.Put32(buf, offBufLength, outCount)
	} else {
		p0 := planes[0]
		hostdev.Put32(buf, offBufBytesUsed, p0.bytesUsed)
		hostdev.Put32(buf, offBufM, p0.memOrFD)
		hostdev.Put32(buf, offBufLength, p0.length)
	}
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func readUint32(ctx context.Context, io usermem.IO, addr hostarch.Addr) (uint32, error) {
	var buf [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return 0, err
	}
	return hostdev.U32At(buf[:], 0), nil
}

func readFormatRequest(ctx context.Context, io usermem.IO, addr hostarch.Addr, buf []byte) (bufType, w, h, fourcc, sizeImage uint32, err error) {
	if err = hostdev.CopyInStruct(ctx, io, addr, buf, len(buf)); err != nil {
		return 0, 0, 0, 0, 0, err
	}
	bufType = hostdev.U32At(buf, 0)
	w = hostdev.U32At(buf, offFormatFmt+0)
	h = hostdev.U32At(buf, offFormatFmt+4)
	fourcc = hostdev.U32At(buf, offFormatFmt+8)
	if isMplaneType(bufType) {
		sizeImage = hostdev.U32At(buf, offFormatFmt+offMplanePlaneFmt)
	} else {
		sizeImage = hostdev.U32At(buf, offFormatFmt+20)
	}
	return bufType, w, h, fourcc, sizeImage, nil
}

func readFormatColor(buf []byte, bufType uint32) v4l2Color {
	if isMplaneType(bufType) {
		return v4l2Color{
			colorspace:   hostdev.U32At(buf, offFormatFmt+16),
			ycbcrEnc:     buf[offFormatFmt+offMplaneYcbcrEnc],
			quantization: buf[offFormatFmt+offMplaneQuantization],
			xferFunc:     buf[offFormatFmt+offMplaneXferFunc],
		}
	}
	return v4l2Color{
		colorspace:   hostdev.U32At(buf, offFormatFmt+24),
		ycbcrEnc:     uint8(hostdev.U32At(buf, offFormatFmt+36)),
		quantization: uint8(hostdev.U32At(buf, offFormatFmt+40)),
		xferFunc:     uint8(hostdev.U32At(buf, offFormatFmt+44)),
	}
}

func writeFmtDesc(ctx context.Context, io usermem.IO, addr hostarch.Addr, buf []byte, flags, fourcc uint32, desc string) error {
	clear(buf[8:])
	hostdev.Put32(buf, 8, flags)
	copy(buf[12:44], desc)
	hostdev.Put32(buf, 44, fourcc)
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func writeStepwiseFrmSize(ctx context.Context, io usermem.IO, addr hostarch.Addr, buf []byte, minW, maxW, stepW, minH, maxH, stepH uint32) error {
	hostdev.Put32(buf, 8, v4l2FrmSizeTypeStepwise)
	hostdev.Put32(buf, offFrmSizeU+0, minW)
	hostdev.Put32(buf, offFrmSizeU+4, maxW)
	hostdev.Put32(buf, offFrmSizeU+8, stepW)
	hostdev.Put32(buf, offFrmSizeU+12, minH)
	hostdev.Put32(buf, offFrmSizeU+16, maxH)
	hostdev.Put32(buf, offFrmSizeU+20, stepH)
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func writeDiscreteFrmIval(ctx context.Context, io usermem.IO, addr hostarch.Addr, buf []byte, idx, maxFPS uint32) error {
	rates := discreteRatesForMaxFPS(maxFPS)
	if int(idx) >= len(rates) {
		return linuxerr.EINVAL
	}
	hostdev.Put32(buf, 16, v4l2FrmIvalTypeDiscrete)
	hostdev.Put32(buf, offFrmIvalU+0, 1)
	hostdev.Put32(buf, offFrmIvalU+4, rates[idx])
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func readReqBufs(ctx context.Context, io usermem.IO, addr hostarch.Addr, buf []byte) (count, bufType, memory uint32, err error) {
	if err = hostdev.CopyInStruct(ctx, io, addr, buf, len(buf)); err != nil {
		return 0, 0, 0, err
	}
	return min(hostdev.U32At(buf, 0), maxQueueSlots), hostdev.U32At(buf, 4), hostdev.U32At(buf, 8), nil
}

func writeReqBufs(ctx context.Context, io usermem.IO, addr hostarch.Addr, buf []byte, count, caps uint32) error {
	hostdev.Put32(buf, 0, count)
	hostdev.Put32(buf, 12, caps)
	return hostdev.CopyOutStruct(ctx, io, addr, buf, len(buf))
}

func readExpBufRequest(ctx context.Context, io usermem.IO, addr hostarch.Addr, buf []byte) (bufType, idx, plane, flags uint32, err error) {
	if err = hostdev.CopyInStruct(ctx, io, addr, buf, len(buf)); err != nil {
		return 0, 0, 0, 0, err
	}
	return hostdev.U32At(buf, 0), hostdev.U32At(buf, 4), hostdev.U32At(buf, 8), hostdev.U32At(buf, 12), nil
}

func expBufOpenFlags(flags uint32) uint32 {
	if flags&linux.O_ACCMODE != 0 {
		return flags & linux.O_ACCMODE
	}
	return uint32(linux.O_RDWR)
}

func readExtControlsHeader(ctx context.Context, io usermem.IO, addr hostarch.Addr, hdr []byte) (uint32, hostarch.Addr, error) {
	if err := hostdev.CopyInStruct(ctx, io, addr, hdr, len(hdr)); err != nil {
		return 0, 0, err
	}
	count := hostdev.U32At(hdr, 4)
	if count > 32 {
		return 0, 0, linuxerr.EINVAL
	}
	return count, hostarch.Addr(hostdev.U64At(hdr, offExtCtrlsPtr)), nil
}

func ioctlMinCaptureBufsGCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr, minBufs func() uint32) error {
	var buf [sizeControl]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2CIDMinBuffersForCapture {
		return linuxerr.EINVAL
	}
	hostdev.Put32(buf[:], 4, minBufs())
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func ioctlMinCaptureBufsQueryCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr, minBufs func() uint32) error {
	var buf [sizeQueryCtrl]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2CIDMinBuffersForCapture {
		return linuxerr.EINVAL
	}
	clear(buf[4:])
	hostdev.Put32(buf[:], 4, v4l2CtrlTypeInteger)
	copy(buf[8:40], "Min Number of Capture Buffers")
	hostdev.Put32(buf[:], 40, 1)
	hostdev.Put32(buf[:], 44, maxQueueSlots)
	hostdev.Put32(buf[:], 48, 1)
	hostdev.Put32(buf[:], 52, minBufs())
	hostdev.Put32(buf[:], 56, v4l2CtrlFlagReadOnly)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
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
