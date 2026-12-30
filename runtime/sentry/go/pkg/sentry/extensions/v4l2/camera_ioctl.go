//go:build linux || android

package v4l2

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (c *cameraFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	t := kernel.TaskFromContext(ctx)
	if t == nil {
		return 0, linuxerr.EINVAL
	}
	cmd := args[1].Uint()
	addr := args[2].Pointer()
	switch cmd {
	case vidiocQueryCap:
		bus := fmt.Sprintf("platform:asl-camera-%d", c.dev.info.CameraIndex)
		return 0, encodeQueryCap(ctx, io, addr, cameraDriverName, c.dev.info.Name, bus, v4l2CameraDeviceCaps)
	case vidiocEnumFmt:
		return 0, c.ioctlEnumFmt(ctx, io, addr)
	case vidiocEnumFrameSizes:
		return 0, c.ioctlEnumFrameSizes(ctx, io, addr)
	case vidiocEnumFrameIntervals:
		return 0, c.ioctlEnumFrameIntervals(ctx, io, addr)
	case vidiocGFmt:
		return 0, c.ioctlGFmt(ctx, io, addr)
	case vidiocSFmt:
		return 0, c.ioctlSetOrTryFmt(ctx, io, addr, true)
	case vidiocTryFmt:
		return 0, c.ioctlSetOrTryFmt(ctx, io, addr, false)
	case vidiocGParm:
		return 0, c.ioctlGParm(ctx, io, addr)
	case vidiocSParm:
		return 0, c.ioctlSParm(ctx, io, addr)
	case vidiocReqBufs:
		return 0, c.ioctlReqBufs(ctx, io, addr)
	case vidiocQueryBuf:
		return 0, c.ioctlQueryBuf(ctx, io, addr)
	case vidiocQBuf:
		return 0, c.ioctlQBuf(ctx, io, addr)
	case vidiocDQBuf:
		return 0, c.ioctlDQBuf(t, io, addr)
	case vidiocExpBuf:
		return 0, c.ioctlExpBuf(t, io, addr)
	case vidiocStreamOn:
		return 0, c.ioctlStreamOn(ctx, io, addr)
	case vidiocStreamOff:
		return 0, c.ioctlStreamOff(ctx, io, addr)
	case vidiocEnumInput:
		return 0, c.ioctlEnumInput(ctx, io, addr)
	case vidiocGInput:
		return 0, c.ioctlGInput(ctx, io, addr)
	case vidiocSInput:
		return 0, c.ioctlSInput(ctx, io, addr)
	case vidiocCropCap:
		return 0, c.ioctlCropCap(ctx, io, addr)
	case vidiocGSelection:
		return 0, c.ioctlGSelection(ctx, io, addr)
	case vidiocGCtrl:
		return 0, ioctlMinCaptureBufsGCtrl(ctx, io, addr, func() uint32 { return camMinCaptureBuf })
	case vidiocQueryCtrl:
		return 0, ioctlMinCaptureBufsQueryCtrl(ctx, io, addr, func() uint32 { return camMinCaptureBuf })
	default:
		return 0, linuxerr.ENOTTY
	}
}

func (*cameraFD) ioctlEnumFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFmtDesc]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	if hostdev.U32At(buf[:], 4) != v4l2BufTypeVideoCapture || int(idx) >= len(camCaptureFormats) {
		return linuxerr.EINVAL
	}
	f := camCaptureFormats[idx]
	return writeFmtDesc(ctx, io, addr, buf[:], 0, f.fourcc, f.desc)
}

func (c *cameraFD) ioctlEnumFrameSizes(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFrmSizeEnum]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	if _, ok := camPixFmtToWire(hostdev.U32At(buf[:], 4)); !ok {
		return linuxerr.EINVAL
	}
	if len(c.dev.info.Sizes) > 0 {
		if int(idx) >= len(c.dev.info.Sizes) {
			return linuxerr.EINVAL
		}
		sz := c.dev.info.Sizes[idx]
		hostdev.Put32(buf[:], 8, v4l2FrmSizeTypeDiscrete)
		hostdev.Put32(buf[:], offFrmSizeU+0, sz.Width)
		hostdev.Put32(buf[:], offFrmSizeU+4, sz.Height)
		return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
	}
	if idx != 0 {
		return linuxerr.EINVAL
	}
	minW := max(c.dev.info.MinWidth, 16)
	minH := max(c.dev.info.MinHeight, 16)
	maxW := max(c.dev.info.MaxWidth, minW)
	maxH := max(c.dev.info.MaxHeight, minH)
	return writeStepwiseFrmSize(ctx, io, addr, buf[:], minW, maxW, 2, minH, maxH, 2)
}

func (c *cameraFD) ioctlEnumFrameIntervals(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFrmIvalEnum]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	idx := hostdev.U32At(buf[:], 0)
	if _, ok := camPixFmtToWire(hostdev.U32At(buf[:], 4)); !ok {
		return linuxerr.EINVAL
	}
	w := hostdev.U32At(buf[:], 8)
	h := hostdev.U32At(buf[:], 12)
	if w == 0 || h == 0 {
		return linuxerr.EINVAL
	}
	return writeDiscreteFrmIval(ctx, io, addr, buf[:], idx, c.dev.maxFPSForSize(w, h))
}

func (c *cameraFD) ioctlGFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeFormat]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	encodePixFmt(buf[:], v4l2BufTypeVideoCapture, c.width, c.height, c.fourcc, c.bpl, c.sizeImage, c.color)
	c.mu.Unlock()
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (c *cameraFD) ioctlSetOrTryFmt(ctx context.Context, io usermem.IO, addr hostarch.Addr, commit bool) error {
	var buf [sizeFormat]byte
	bufType, reqW, reqH, fourcc, _, err := readFormatRequest(ctx, io, addr, buf[:])
	if err != nil {
		return err
	}
	if bufType != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}
	if _, ok := camPixFmtToWire(fourcc); !ok {
		fourcc = pixFmtNV12
	}
	w, h, maxFPS := c.dev.snapResolution(reqW, reqH)
	bpl := defaultBytesPerLine(fourcc, w)
	sz, ok := calcFrameSizeChecked(fourcc, w, h)
	if !ok {
		return linuxerr.EINVAL
	}

	c.mu.Lock()
	if commit {
		if c.streaming || c.starting {
			c.mu.Unlock()
			return linuxerr.EBUSY
		}
		c.fourcc = fourcc
		c.width, c.height = w, h
		c.bpl, c.sizeImage = bpl, sz
		c.fps = min(max(c.fps, 1), maxFPS)
		c.color = colorMetaToV4L2(0, 0, 0, w, h)
	}
	col := c.color
	c.mu.Unlock()
	encodePixFmt(buf[:], v4l2BufTypeVideoCapture, w, h, fourcc, bpl, sz, col)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (c *cameraFD) ioctlGParm(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeStreamParm]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	fps := max(c.fps, 1)
	c.mu.Unlock()
	encodeStreamParm(buf[:], v4l2BufTypeVideoCapture, 1, fps)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (c *cameraFD) ioctlSParm(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeStreamParm]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}
	num := hostdev.U32At(buf[:], 12)
	den := hostdev.U32At(buf[:], 16)
	c.mu.Lock()
	maxFPS := c.dev.maxFPSForSize(c.width, c.height)
	fps := c.fps
	if num > 0 && den > 0 {
		fps = max(den/num, 1)
	}
	fps = min(max(fps, 1), maxFPS)
	c.fps = fps
	c.mu.Unlock()
	encodeStreamParm(buf[:], v4l2BufTypeVideoCapture, 1, fps)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (*cameraFD) ioctlEnumInput(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeInput]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != 0 {
		return linuxerr.EINVAL
	}
	clear(buf[4:])
	copy(buf[4:36], "Camera 1")
	hostdev.Put32(buf[:], 36, v4l2InputTypeCamera)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (*cameraFD) ioctlGInput(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [4]byte
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (*cameraFD) ioctlSInput(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	idx, err := readUint32(ctx, io, addr)
	if err != nil {
		return err
	}
	if idx != 0 {
		return linuxerr.EINVAL
	}
	var buf [4]byte
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (c *cameraFD) ioctlCropCap(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeCropCap]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	w, h := c.width, c.height
	c.mu.Unlock()
	clear(buf[4:])
	hostdev.Put32(buf[:], 12, w)
	hostdev.Put32(buf[:], 16, h)
	hostdev.Put32(buf[:], 28, w)
	hostdev.Put32(buf[:], 32, h)
	hostdev.Put32(buf[:], 36, 1)
	hostdev.Put32(buf[:], 40, 1)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (c *cameraFD) ioctlGSelection(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeSelection]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:], len(buf)); err != nil {
		return err
	}
	if hostdev.U32At(buf[:], 0) != v4l2BufTypeVideoCapture {
		return linuxerr.EINVAL
	}
	switch hostdev.U32At(buf[:], 4) {
	case v4l2SelTgtCrop, v4l2SelTgtCropDefault, v4l2SelTgtCropBounds:
	default:
		return linuxerr.EINVAL
	}
	c.mu.Lock()
	w, h := c.width, c.height
	c.mu.Unlock()
	clear(buf[offSelectionRect:])
	hostdev.Put32(buf[:], offSelectionRect+8, w)
	hostdev.Put32(buf[:], offSelectionRect+12, h)
	return hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}
