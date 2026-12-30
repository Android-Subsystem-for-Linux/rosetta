//go:build linux || android

// Package vinput implements seven virtual Linux evdev input character devices
// (/dev/input/event0..6) backed by the host GraphicsService InputHub SEQPACKET socket.
package vinput

import (
	"fmt"
	"strings"
)

const (
	// CharMajor and base minor for Linux evdev (/dev/input/event0..6).
	// Wire device indices, packet framing sizes, absCoordMax, and mtMaxSlots are
	// generated into `input_abi_generated.go` from `contracts/abi/rust/input/src/lib.rs`.
	CharMajor = 13
	MinorBase = 64

	evVersion = 0x010001
	busVirt   = 0x0006
	vendorID  = 0x1af4

	// Linux input event types.
	evSyn = 0x00
	evKey = 0x01
	evRel = 0x02
	evAbs = 0x03
	evMsc = 0x04
	evSw  = 0x05
	evLed = 0x11
	evSnd = 0x12
	evRep = 0x14
	evFF  = 0x15
	evMax = 0x1f

	// Synchronization event codes.
	synReport  = 0x00
	synDropped = 0x03

	// Input device properties.
	inputPropPointer = 0x00
	inputPropDirect  = 0x01

	// Key/button codes.
	btnLeft          = 0x110
	btnRight         = 0x111
	btnMiddle        = 0x112
	btnSide          = 0x113
	btnExtra         = 0x114
	btnToolPen       = 0x140
	btnToolRubber    = 0x141
	btnToolFinger    = 0x145
	btnToolQuinttap  = 0x148
	btnTouch         = 0x14a
	btnStylus        = 0x14b
	btnStylus2       = 0x14c
	btnToolDoubletap = 0x14d
	btnToolTripletap = 0x14e
	btnToolQuadtap   = 0x14f
	keyMax           = 0x2ff

	// Relative axes.
	relX           = 0x00
	relY           = 0x01
	relHWheel      = 0x06
	relWheel       = 0x08
	relWheelHiRes  = 0x0b
	relHWheelHiRes = 0x0c
	relMax         = 0x0f

	// Absolute axes.
	absX            = 0x00
	absY            = 0x01
	absPressure     = 0x18
	absDistance     = 0x19
	absTiltX        = 0x1a
	absTiltY        = 0x1b
	absMTSlot       = 0x2f
	absMTPositionX  = 0x35
	absMTPositionY  = 0x36
	absMTToolType   = 0x37
	absMTTrackingID = 0x39
	absMax          = 0x3f

	// tiltResolution is 180/pi (units/radian) for 1-degree ABS_TILT_{X,Y} axes.
	tiltResolution = 57

	// Fixed 400x400 mm isotropic touchpad coordinate space (100 units/mm).
	touchpadAbsMax     = 40000
	touchpadResolution = 100

	// mtToolMax is the kernel's MT_TOOL_MAX; the host retags cancelled contacts as
	// MT_TOOL_PALM (2) so libinput reports a touch cancel instead of a touch up.
	mtToolMax = 0x0f

	// evdev ioctl encoding constants.
	evIocType      = 'E'
	evNRVersion    = 0x01
	evNRID         = 0x02
	evNRName       = 0x06
	evNRPhys       = 0x07
	evNRUniq       = 0x08
	evNRProp       = 0x09
	evNRMTSlots    = 0x0a
	evNRKey        = 0x18
	evNRLed        = 0x19
	evNRSnd        = 0x1a
	evNRSw         = 0x1b
	evNRBitBase    = 0x20
	evNRBitEnd     = 0x3f
	evNRAbsBase    = 0x40
	evNRAbsEnd     = 0x7f
	evNRGrab       = 0x90
	evNRSClockID   = 0xa0
	sizeInputEvent = inputEventWireBytes
	sizeAbsInfo    = 24
	ringCapacity   = 4096
)

type absInfo struct {
	value      int32
	minimum    int32
	maximum    int32
	fuzz       int32
	flat       int32
	resolution int32
}

type deviceSpec struct {
	index     int
	minor     uint32
	name      string
	phys      string
	product   uint16
	udevProps string
	evBits    []byte
	propBit   []byte
	keyBits   []byte
	relBits   []byte
	absBits   []byte
	absAxes   map[uint16]absInfo
}

func makeBitmap(maxBit int, bits ...int) []byte {
	b := make([]byte, (maxBit+8)/8)
	for _, bit := range bits {
		if bit >= 0 && bit <= maxBit {
			b[bit/8] |= 1 << (uint(bit) % 8)
		}
	}
	return b
}

func makeBitmapRange(maxBit, lo, hi int) []byte {
	b := make([]byte, (maxBit+8)/8)
	for bit := lo; bit <= hi && bit <= maxBit; bit++ {
		b[bit/8] |= 1 << (uint(bit) % 8)
	}
	return b
}

// formatSysfsBitmap formats a little-endian capability byte slice in Linux's
// 64-bit space-separated hex word order (most-significant word first, leading
// zero words trimmed, single "0" when empty).
func formatSysfsBitmap(b []byte) string {
	nWords := (len(b) + 7) / 8
	if nWords == 0 {
		return "0\n"
	}
	words := make([]uint64, nWords)
	for i, v := range b {
		words[i/8] |= uint64(v) << (uint(i%8) * 8)
	}
	top := nWords - 1
	for top > 0 && words[top] == 0 {
		top--
	}
	var sb strings.Builder
	for i := top; i >= 0; i-- {
		if i == top {
			fmt.Fprintf(&sb, "%x", words[i])
		} else {
			fmt.Fprintf(&sb, " %016x", words[i])
		}
	}
	sb.WriteByte('\n')
	return sb.String()
}

func newTabletDeviceSpec(index int, name string, product uint16, propBit int, resX, resY int32) deviceSpec {
	return deviceSpec{
		index:     index,
		minor:     MinorBase + uint32(index),
		name:      name,
		phys:      fmt.Sprintf("asl/input%d", index),
		product:   product,
		udevProps: "E:ID_INPUT_TABLET=1\n",
		evBits:    makeBitmap(evMax, evSyn, evKey, evAbs),
		propBit:   makeBitmap(31, propBit),
		keyBits:   makeBitmap(keyMax, btnToolPen, btnToolRubber, btnTouch, btnStylus, btnStylus2),
		relBits:   makeBitmap(relMax),
		absBits:   makeBitmap(absMax, absX, absY, absPressure, absDistance, absTiltX, absTiltY),
		absAxes: map[uint16]absInfo{
			absX:        {minimum: 0, maximum: absCoordMax, resolution: resX},
			absY:        {minimum: 0, maximum: absCoordMax, resolution: resY},
			absPressure: {minimum: 0, maximum: inputPressureMax},
			absDistance: {minimum: 0, maximum: inputDistanceMax},
			absTiltX:    {minimum: -inputTiltMax, maximum: inputTiltMax, resolution: tiltResolution},
			absTiltY:    {minimum: -inputTiltMax, maximum: inputTiltMax, resolution: tiltResolution},
		},
	}
}

func defaultDeviceSpecs() [NumDevices]deviceSpec {
	// Default phone display physical size (~70mm x 150mm) yields realistic
	// touch and tablet resolution until host geometry updates it.
	resX := int32((absCoordMax + 1) / 70)
	resY := int32((absCoordMax + 1) / 150)

	return [NumDevices]deviceSpec{
		DevTouch: {
			index:     DevTouch,
			minor:     MinorBase + DevTouch,
			name:      "asl-touchscreen",
			phys:      "asl/input0",
			product:   0x0010,
			udevProps: "E:ID_INPUT_TOUCHSCREEN=1\n",
			evBits:    makeBitmap(evMax, evSyn, evKey, evAbs),
			propBit:   makeBitmap(31, inputPropDirect),
			keyBits:   makeBitmap(keyMax, btnTouch),
			relBits:   makeBitmap(relMax),
			absBits:   makeBitmap(absMax, absX, absY, absMTSlot, absMTPositionX, absMTPositionY, absMTToolType, absMTTrackingID),
			absAxes: map[uint16]absInfo{
				absX:            {minimum: 0, maximum: absCoordMax, resolution: resX},
				absY:            {minimum: 0, maximum: absCoordMax, resolution: resY},
				absMTSlot:       {minimum: 0, maximum: mtMaxSlots - 1},
				absMTPositionX:  {minimum: 0, maximum: absCoordMax, resolution: resX},
				absMTPositionY:  {minimum: 0, maximum: absCoordMax, resolution: resY},
				absMTToolType:   {minimum: 0, maximum: mtToolMax},
				absMTTrackingID: {minimum: 0, maximum: 65535},
			},
		},
		DevKeyboard: {
			index:     DevKeyboard,
			minor:     MinorBase + DevKeyboard,
			name:      "asl-keyboard",
			phys:      "asl/input1",
			product:   0x0011,
			udevProps: "E:ID_INPUT_KEYBOARD=1\nE:ID_INPUT_KEY=1\n",
			// Intentionally omit EV_REP so compositors synthesize repeat via wl_keyboard.repeat_info.
			evBits:  makeBitmap(evMax, evSyn, evKey),
			propBit: makeBitmap(31),
			keyBits: makeBitmapRange(keyMax, 1, 248),
			relBits: makeBitmap(relMax),
			absBits: makeBitmap(absMax),
		},
		DevRelMouse: {
			index:     DevRelMouse,
			minor:     MinorBase + DevRelMouse,
			name:      "asl-mouse",
			phys:      "asl/input2",
			product:   0x0012,
			udevProps: "E:ID_INPUT_MOUSE=1\n",
			evBits:    makeBitmap(evMax, evSyn, evKey, evRel),
			propBit:   makeBitmap(31, inputPropPointer),
			keyBits:   makeBitmap(keyMax, btnLeft, btnRight, btnMiddle, btnSide, btnExtra),
			relBits:   makeBitmap(relMax, relX, relY, relHWheel, relWheel, relWheelHiRes, relHWheelHiRes),
			absBits:   makeBitmap(absMax),
		},
		DevAbsMouse: {
			index:     DevAbsMouse,
			minor:     MinorBase + DevAbsMouse,
			name:      "asl-tablet",
			phys:      "asl/input3",
			product:   0x0013,
			udevProps: "E:ID_INPUT_MOUSE=1\n",
			// Absolute pointer (virtio-tablet style): EV_ABS + BTN_LEFT..BTN_EXTRA, no BTN_TOUCH.
			evBits:  makeBitmap(evMax, evSyn, evKey, evAbs),
			propBit: makeBitmap(31),
			keyBits: makeBitmap(keyMax, btnLeft, btnRight, btnMiddle, btnSide, btnExtra),
			relBits: makeBitmap(relMax),
			absBits: makeBitmap(absMax, absX, absY),
			absAxes: map[uint16]absInfo{
				absX: {minimum: 0, maximum: absCoordMax},
				absY: {minimum: 0, maximum: absCoordMax},
			},
		},
		DevStylus:         newTabletDeviceSpec(DevStylus, "asl-stylus", 0x0014, inputPropDirect, resX, resY),
		DevGraphicsTablet: newTabletDeviceSpec(DevGraphicsTablet, "asl-graphics-tablet", 0x0015, inputPropPointer, resX, resY),
		DevTouchpad: {
			index:     DevTouchpad,
			minor:     MinorBase + DevTouchpad,
			name:      "asl-touchpad",
			phys:      "asl/input6",
			product:   0x0016,
			udevProps: "E:ID_INPUT_TOUCHPAD=1\n",
			// Buttonless pointer touchpad (no BTN_LEFT, no INPUT_PROP_BUTTONPAD) so libinput
			// avoids bottom click-area deadzones and enables tap-to-click by default.
			evBits:  makeBitmap(evMax, evSyn, evKey, evAbs),
			propBit: makeBitmap(31, inputPropPointer),
			keyBits: makeBitmap(keyMax, btnTouch, btnToolFinger, btnToolDoubletap, btnToolTripletap, btnToolQuadtap, btnToolQuinttap),
			relBits: makeBitmap(relMax),
			absBits: makeBitmap(absMax, absX, absY, absMTSlot, absMTPositionX, absMTPositionY, absMTToolType, absMTTrackingID),
			absAxes: map[uint16]absInfo{
				absX:            {minimum: 0, maximum: touchpadAbsMax, resolution: touchpadResolution},
				absY:            {minimum: 0, maximum: touchpadAbsMax, resolution: touchpadResolution},
				absMTSlot:       {minimum: 0, maximum: mtMaxSlots - 1},
				absMTPositionX:  {minimum: 0, maximum: touchpadAbsMax, resolution: touchpadResolution},
				absMTPositionY:  {minimum: 0, maximum: touchpadAbsMax, resolution: touchpadResolution},
				absMTToolType:   {minimum: 0, maximum: mtToolMax},
				absMTTrackingID: {minimum: 0, maximum: 65535},
			},
		},
	}
}
