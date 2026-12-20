//go:build linux || android

package v4l2

import (
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/usermem"
)

type encCtrlMeta struct {
	id         uint32
	ctrlType   uint32
	name       string
	minVal     int32
	maxVal     int32
	step       int32
	defaultVal int32
	flags      uint32
	menu       map[uint32]string
}

var (
	encBitrateModeMenu = map[uint32]string{
		encBitrateModeVBR: "Variable Bitrate",
		encBitrateModeCBR: "Constant Bitrate",
	}
	encHeaderModeMenu = map[uint32]string{
		0: "Separate Buffer",
		1: "Joined With 1st Frame",
	}
	encH264ProfileMenu = map[uint32]string{
		0: "Baseline",
		1: "Constrained Baseline",
		2: "Main",
		4: "High",
	}
	encH264LevelMenu = map[uint32]string{
		0: "1", 1: "1b", 2: "1.1", 3: "1.2", 4: "1.3",
		5: "2", 6: "2.1", 7: "2.2",
		8: "3", 9: "3.1", 10: "3.2",
		11: "4", 12: "4.1", 13: "4.2",
		14: "5", 15: "5.1", 16: "5.2",
	}
	encHEVCProfileMenu = map[uint32]string{
		0: "Main",
	}
	encHEVCLevelMenu = map[uint32]string{
		0: "1", 1: "2", 2: "2.1",
		3: "3", 4: "3.1",
		5: "4", 6: "4.1",
		7: "5", 8: "5.1", 9: "5.2",
	}
)

// encCtrlListLocked returns encoder controls sorted in strict ascending ID
// order so V4L2_CTRL_FLAG_NEXT_CTRL enumeration conforms to Linux V4L2.
func (e *encoderFD) encCtrlListLocked() []encCtrlMeta {
	maxBR := int32(e.maxBitrateLocked())
	defBR := min(int32(encDefaultBitrate), maxBR)
	return []encCtrlMeta{
		{
			id: v4l2CIDMinBuffersForCapture, ctrlType: v4l2CtrlTypeInteger,
			name: "Min Number of Capture Buffers", minVal: 1, maxVal: maxQueueSlots, step: 1,
			defaultVal: encMinCaptureBufs, flags: v4l2CtrlFlagReadOnly,
		},
		{
			id: v4l2CIDMinBuffersForOutput, ctrlType: v4l2CtrlTypeInteger,
			name: "Min Number of Output Buffers", minVal: 1, maxVal: maxQueueSlots, step: 1,
			defaultVal: encMinOutputBufs, flags: v4l2CtrlFlagReadOnly,
		},
		{
			id: v4l2CIDMpegVideoBFrames, ctrlType: v4l2CtrlTypeInteger,
			name: "Video B Frames", minVal: 0, maxVal: 0, step: 1, defaultVal: 0,
		},
		{
			id: v4l2CIDMpegVideoGOPSize, ctrlType: v4l2CtrlTypeInteger,
			name: "Video GOP Size", minVal: 0, maxVal: 600, step: 1, defaultVal: 30,
		},
		{
			id: v4l2CIDMpegVideoBitrateMode, ctrlType: v4l2CtrlTypeMenu,
			name: "Video Bitrate Mode", minVal: 0, maxVal: 1, step: 1, defaultVal: encBitrateModeVBR,
			menu: encBitrateModeMenu,
		},
		{
			id: v4l2CIDMpegVideoBitrate, ctrlType: v4l2CtrlTypeInteger,
			name: "Video Bitrate", minVal: encMinBitrate, maxVal: maxBR, step: 1, defaultVal: defBR,
		},
		{
			id: v4l2CIDMpegVideoHeaderMode, ctrlType: v4l2CtrlTypeMenu,
			name: "Sequence Header Mode", minVal: 0, maxVal: 1, step: 1, defaultVal: 0,
			menu: encHeaderModeMenu,
		},
		{
			id: v4l2CIDMpegVideoForceKeyFrame, ctrlType: v4l2CtrlTypeButton,
			name: "Force Key Frame", minVal: 0, maxVal: 0, step: 0, defaultVal: 0,
			flags: v4l2CtrlFlagWriteOnly | v4l2CtrlFlagExecuteOnWrite,
		},
		{
			id: v4l2CIDMpegVideoH264Level, ctrlType: v4l2CtrlTypeMenu,
			name: "H264 Level", minVal: 0, maxVal: 16, step: 1, defaultVal: 12,
			menu: encH264LevelMenu,
		},
		{
			id: v4l2CIDMpegVideoH264Profile, ctrlType: v4l2CtrlTypeMenu,
			name: "H264 Profile", minVal: 0, maxVal: 4, step: 1, defaultVal: 4,
			menu: encH264ProfileMenu,
		},
		{
			id: v4l2CIDMpegVideoHEVCProfile, ctrlType: v4l2CtrlTypeMenu,
			name: "HEVC Profile", minVal: 0, maxVal: 0, step: 1, defaultVal: 0,
			menu: encHEVCProfileMenu,
		},
		{
			id: v4l2CIDMpegVideoHEVCLevel, ctrlType: v4l2CtrlTypeMenu,
			name: "HEVC Level", minVal: 0, maxVal: 9, step: 1, defaultVal: 6,
			menu: encHEVCLevelMenu,
		},
		{
			id: v4l2CIDMpegVideoPrependSPSPPS, ctrlType: v4l2CtrlTypeBoolean,
			name: "Prepend SPS and PPS to IDR", minVal: 0, maxVal: 1, step: 1, defaultVal: 1,
		},
	}
}

func (e *encoderFD) lookupCtrlLocked(rawID uint32) (encCtrlMeta, bool) {
	next := rawID&v4l2CtrlFlagNextCtrl != 0
	id := rawID & v4l2CtrlIDMask
	for _, m := range e.encCtrlListLocked() {
		if next {
			if m.id > id {
				return m, true
			}
			continue
		}
		if m.id == id {
			return m, true
		}
	}
	return encCtrlMeta{}, false
}

func (e *encoderFD) getCtrlValueLocked(id uint32) (int32, error) {
	switch id {
	case v4l2CIDMinBuffersForCapture:
		return encMinCaptureBufs, nil
	case v4l2CIDMinBuffersForOutput:
		return encMinOutputBufs, nil
	case v4l2CIDMpegVideoBFrames:
		return 0, nil
	case v4l2CIDMpegVideoGOPSize:
		return int32(e.gopSize), nil
	case v4l2CIDMpegVideoBitrateMode:
		return int32(e.bitrateMode), nil
	case v4l2CIDMpegVideoBitrate:
		return int32(e.bitrate), nil
	case v4l2CIDMpegVideoHeaderMode:
		return int32(e.headerMode), nil
	case v4l2CIDMpegVideoForceKeyFrame:
		return 0, linuxerr.EACCES
	case v4l2CIDMpegVideoH264Level:
		return int32(e.h264Level), nil
	case v4l2CIDMpegVideoH264Profile:
		return int32(e.h264Profile), nil
	case v4l2CIDMpegVideoHEVCProfile:
		return int32(e.hevcProfile), nil
	case v4l2CIDMpegVideoHEVCLevel:
		return int32(e.hevcLevel), nil
	case v4l2CIDMpegVideoPrependSPSPPS:
		return int32(e.prependSPSPPS), nil
	default:
		return 0, linuxerr.EINVAL
	}
}

func (e *encoderFD) validateCtrlValueLocked(id uint32, val int32) (int32, error) {
	m, ok := e.lookupCtrlLocked(id)
	if !ok {
		return 0, linuxerr.EINVAL
	}
	if m.flags&v4l2CtrlFlagReadOnly != 0 {
		return 0, linuxerr.EACCES
	}
	if m.ctrlType == v4l2CtrlTypeButton {
		return 0, nil
	}
	if val < m.minVal || val > m.maxVal {
		return 0, linuxerr.ERANGE
	}
	if m.ctrlType == v4l2CtrlTypeMenu {
		if _, valid := m.menu[uint32(val)]; !valid {
			return 0, linuxerr.EINVAL
		}
		if id == v4l2CIDMpegVideoBitrateMode {
			flags := e.activeCapLocked().flags
			if flags != 0 {
				if val == encBitrateModeVBR && flags&encCapFlagVBR == 0 {
					return 0, linuxerr.EINVAL
				}
				if val == encBitrateModeCBR && flags&encCapFlagCBR == 0 {
					return 0, linuxerr.EINVAL
				}
			}
		}
	}
	return val, nil
}

type encDynamicUpdate struct {
	mask    uint32
	bitrate uint32
	forceKF uint32
}

func (e *encoderFD) applyCtrlLocked(id uint32, val int32, upd *encDynamicUpdate) {
	switch id {
	case v4l2CIDMpegVideoBFrames:
		// Always 0 (validated by min=max=0).
	case v4l2CIDMpegVideoGOPSize:
		e.gopSize = uint32(val)
	case v4l2CIDMpegVideoBitrateMode:
		e.bitrateMode = uint32(val)
	case v4l2CIDMpegVideoBitrate:
		e.bitrate = uint32(val)
		upd.mask |= encParamBitrate
		upd.bitrate = uint32(val)
	case v4l2CIDMpegVideoHeaderMode:
		e.headerMode = uint32(val)
	case v4l2CIDMpegVideoForceKeyFrame:
		e.pendingForceKF = true
		upd.mask |= encParamForceKeyframe
		upd.forceKF = 1
	case v4l2CIDMpegVideoH264Level:
		e.h264Level = uint32(val)
	case v4l2CIDMpegVideoH264Profile:
		e.h264Profile = uint32(val)
	case v4l2CIDMpegVideoHEVCProfile:
		e.hevcProfile = uint32(val)
	case v4l2CIDMpegVideoHEVCLevel:
		e.hevcLevel = uint32(val)
	case v4l2CIDMpegVideoPrependSPSPPS:
		e.prependSPSPPS = uint32(val)
	}
}

func (e *encoderFD) ioctlGCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeControl]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	e.mu.Lock()
	val, err := e.getCtrlValueLocked(u32At(buf[:], 0))
	e.mu.Unlock()
	if err != nil {
		return err
	}
	put32(buf[:], 4, uint32(val))
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (e *encoderFD) ioctlSCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeControl]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	id := u32At(buf[:], 0)
	reqVal := int32(u32At(buf[:], 4))

	e.mu.Lock()
	val, err := e.validateCtrlValueLocked(id, reqVal)
	if err != nil {
		e.mu.Unlock()
		return err
	}
	var upd encDynamicUpdate
	e.applyCtrlLocked(id, val, &upd)
	shouldSend := upd.mask != 0 && e.encoderCreated && e.client != nil
	client := e.client
	e.mu.Unlock()

	if shouldSend {
		if err := client.setEncParams(upd.mask, upd.bitrate, upd.forceKF, 0, 0); err != nil {
			return err
		}
	}
	put32(buf[:], 4, uint32(val))
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (e *encoderFD) ioctlGExtCtrls(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var hdr [sizeExtControls]byte
	if err := copyInStruct(ctx, io, addr, hdr[:]); err != nil {
		return err
	}
	count := u32At(hdr[:], 4)
	if count == 0 {
		return nil
	}
	if count > 32 {
		return linuxerr.EINVAL
	}
	ptr := hostarch.Addr(u64At(hdr[:], offExtCtrlsPtr))
	for i := range count {
		ctrlAddr := ptr + hostarch.Addr(i*sizeExtControl)
		var ctrl [sizeExtControl]byte
		if err := copyInStruct(ctx, io, ctrlAddr, ctrl[:]); err != nil {
			return err
		}
		e.mu.Lock()
		val, err := e.getCtrlValueLocked(u32At(ctrl[:], 0))
		e.mu.Unlock()
		if err != nil {
			put32(hdr[:], offExtCtrlsErr, i)
			_ = copyOutStruct(ctx, io, addr, hdr[:])
			return err
		}
		put32(ctrl[:], offExtCtrlVal, uint32(val))
		if err := copyOutStruct(ctx, io, ctrlAddr, ctrl[:]); err != nil {
			return err
		}
	}
	return nil
}

func (e *encoderFD) ioctlSOrTryExtCtrls(ctx context.Context, io usermem.IO, addr hostarch.Addr, commit bool) error {
	var hdr [sizeExtControls]byte
	if err := copyInStruct(ctx, io, addr, hdr[:]); err != nil {
		return err
	}
	count := u32At(hdr[:], 4)
	if count == 0 {
		return nil
	}
	if count > 32 {
		return linuxerr.EINVAL
	}
	ptr := hostarch.Addr(u64At(hdr[:], offExtCtrlsPtr))
	type parsedCtrl struct {
		addr hostarch.Addr
		raw  [sizeExtControl]byte
		id   uint32
		val  int32
	}
	items := make([]parsedCtrl, count)
	for i := range count {
		items[i].addr = ptr + hostarch.Addr(i*sizeExtControl)
		if err := copyInStruct(ctx, io, items[i].addr, items[i].raw[:]); err != nil {
			return err
		}
		items[i].id = u32At(items[i].raw[:], 0)
		items[i].val = int32(u32At(items[i].raw[:], offExtCtrlVal))
	}

	e.mu.Lock()
	for i := range items {
		val, err := e.validateCtrlValueLocked(items[i].id, items[i].val)
		if err != nil {
			e.mu.Unlock()
			put32(hdr[:], offExtCtrlsErr, uint32(i))
			_ = copyOutStruct(ctx, io, addr, hdr[:])
			return err
		}
		items[i].val = val
	}
	var upd encDynamicUpdate
	if commit {
		for _, it := range items {
			e.applyCtrlLocked(it.id, it.val, &upd)
		}
	}
	shouldSend := commit && upd.mask != 0 && e.encoderCreated && e.client != nil
	client := e.client
	e.mu.Unlock()

	if shouldSend {
		if err := client.setEncParams(upd.mask, upd.bitrate, upd.forceKF, 0, 0); err != nil {
			return err
		}
	}
	for i := range items {
		put32(items[i].raw[:], offExtCtrlVal, uint32(items[i].val))
		if err := copyOutStruct(ctx, io, items[i].addr, items[i].raw[:]); err != nil {
			return err
		}
	}
	return nil
}

func (e *encoderFD) ioctlQueryCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeQueryCtrl]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	e.mu.Lock()
	m, ok := e.lookupCtrlLocked(u32At(buf[:], 0))
	e.mu.Unlock()
	if !ok {
		return linuxerr.EINVAL
	}
	clear(buf[:])
	put32(buf[:], 0, m.id)
	put32(buf[:], 4, m.ctrlType)
	copy(buf[8:39], m.name)
	put32(buf[:], 40, uint32(m.minVal))
	put32(buf[:], 44, uint32(m.maxVal))
	put32(buf[:], 48, uint32(m.step))
	put32(buf[:], 52, uint32(m.defaultVal))
	put32(buf[:], 56, m.flags)
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (e *encoderFD) ioctlQueryExtCtrl(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeQueryExtCtrl]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	e.mu.Lock()
	m, ok := e.lookupCtrlLocked(u32At(buf[:], 0))
	e.mu.Unlock()
	if !ok {
		return linuxerr.EINVAL
	}
	clear(buf[:])
	put32(buf[:], 0, m.id)
	put32(buf[:], 4, m.ctrlType)
	copy(buf[8:39], m.name)
	putI64(buf[:], 40, int64(m.minVal))
	putI64(buf[:], 48, int64(m.maxVal))
	put64(buf[:], 56, uint64(m.step))
	putI64(buf[:], 64, int64(m.defaultVal))
	put32(buf[:], 72, m.flags)
	put32(buf[:], 76, 4) // elem_size
	put32(buf[:], 80, 1) // elems
	return copyOutStruct(ctx, io, addr, buf[:])
}

func (e *encoderFD) ioctlQueryMenu(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeQueryMenu]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	id := u32At(buf[:], 0)
	idx := u32At(buf[:], 4)
	e.mu.Lock()
	m, ok := e.lookupCtrlLocked(id)
	e.mu.Unlock()
	if !ok || m.ctrlType != v4l2CtrlTypeMenu {
		return linuxerr.EINVAL
	}
	label, exists := m.menu[idx]
	if !exists {
		return linuxerr.EINVAL
	}
	clear(buf[8:])
	copy(buf[8:39], label)
	return copyOutStruct(ctx, io, addr, buf[:])
}
