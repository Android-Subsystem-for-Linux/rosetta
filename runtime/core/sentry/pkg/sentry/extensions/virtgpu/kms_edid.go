//go:build linux || android

package virtgpu

import (
	"encoding/binary"
	"fmt"
)

func put16(b []byte, off int, v uint16) {
	binary.LittleEndian.PutUint16(b[off:off+2], v)
}

func u16At(b []byte, off int) uint16 {
	return binary.LittleEndian.Uint16(b[off : off+2])
}

func encodeModeInfo(dst []byte, width, height, refreshMHz uint32, preferred bool) {
	clear(dst[:sizeDrmModeInfo])
	if width == 0 {
		width = 1080
	}
	if height == 0 {
		height = 1920
	}
	if refreshMHz == 0 {
		refreshMHz = 60000
	}
	const (
		hfp   = 48
		hsync = 32
		hbp   = 80
		vfp   = 3
		vsync = 7
		vbp   = 35
	)
	hdisplay := uint16(min(width, 0xffff))
	vdisplay := uint16(min(height, 0xffff))
	hsyncStart := hdisplay + hfp
	hsyncEnd := hsyncStart + hsync
	htotal := hsyncEnd + hbp
	vsyncStart := vdisplay + vfp
	vsyncEnd := vsyncStart + vsync
	vtotal := vsyncEnd + vbp
	vrefresh := (refreshMHz + 500) / 1000
	if vrefresh == 0 {
		vrefresh = 60
	}
	clockKHz := uint32((uint64(htotal) * uint64(vtotal) * uint64(refreshMHz)) / 1_000_000)
	if clockKHz == 0 {
		clockKHz = 1
	}

	put32(dst, 0, clockKHz)
	put16(dst, 4, hdisplay)
	put16(dst, 6, hsyncStart)
	put16(dst, 8, hsyncEnd)
	put16(dst, 10, htotal)
	put16(dst, 12, 0) // hskew
	put16(dst, 14, vdisplay)
	put16(dst, 16, vsyncStart)
	put16(dst, 18, vsyncEnd)
	put16(dst, 20, vtotal)
	put16(dst, 22, 0) // vscan
	put32(dst, 24, vrefresh)
	modeType := uint32(drmModeTypeDriver)
	if preferred {
		modeType |= drmModeTypePreferred
	}
	put32(dst, 28, drmModeFlagPHSync|drmModeFlagPVSync)
	put32(dst, 32, modeType)
	name := fmt.Sprintf("%dx%d", width, height)
	copy(dst[36:67], name)
}

// buildInFormatsBlob encodes struct drm_format_modifier_blob declaring ONLY
// valid explicit modifier DRM_FORMAT_MOD_LINEAR (never DRM_FORMAT_MOD_INVALID).
func buildInFormatsBlob(formats []uint32) []byte {
	n := len(formats)
	if n > 64 {
		n = 64
	}
	fmtBytes := n * 4
	modOff := (sizeDrmFormatModifierBlob + fmtBytes + 7) &^ 7
	buf := make([]byte, modOff+sizeDrmFormatModifier)
	put32(buf, 0, 1) // FORMAT_BLOB_CURRENT
	put32(buf, 4, 0) // flags
	put32(buf, 8, uint32(n))
	put32(buf, 12, sizeDrmFormatModifierBlob)
	put32(buf, 16, 1) // count_modifiers
	put32(buf, 20, uint32(modOff))
	for i := range n {
		put32(buf, sizeDrmFormatModifierBlob+i*4, formats[i])
	}
	var mask uint64
	if n == 64 {
		mask = ^uint64(0)
	} else if n > 0 {
		mask = (uint64(1) << n) - 1
	}
	put64(buf, modOff, mask)
	put32(buf, modOff+8, 0) // offset
	put32(buf, modOff+12, 0)
	put64(buf, modOff+16, drmFormatModLinear)
	return buf
}

// buildEDID14 builds a valid 128-byte EDID 1.4 block for the virtual DSI panel
// with exact pixel timing, physical mm dimensions, and monitor name descriptor.
func buildEDID14(width, height, refreshMHz, mmWidth, mmHeight uint32) []byte {
	var edid [128]byte
	// Header: 00 FF FF FF FF FF FF 00.
	copy(edid[0:8], []byte{0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00})
	// Manufacturer ID "ASL": A=1, S=19, L=12 => (1<<10)|(19<<5)|12 = 0x066C BE.
	edid[8] = 0x06
	edid[9] = 0x6c
	// Product code 0x0001 LE, serial 1 LE, week 1, year 2026 (2026-1990=36).
	edid[10] = 0x01
	edid[12] = 0x01
	edid[16] = 1
	edid[17] = 36
	// EDID version 1.4.
	edid[18] = 1
	edid[19] = 4
	// Digital input, 8 bits per primary color.
	edid[20] = 0xa0
	// Screen size in cm (clamped to 1..255).
	edid[21] = uint8(clampMin1((mmWidth+5)/10, 255))
	edid[22] = uint8(clampMin1((mmHeight+5)/10, 255))
	// Gamma 2.2 ((2.2 * 100) - 100 = 120).
	edid[23] = 120
	// Features: RGB 4:4:4, preferred timing mode in DTD1 (bit 1).
	edid[24] = 0x02
	// Standard sRGB chromaticity coordinates.
	copy(edid[25:35], []byte{0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54})

	// Detailed Timing Descriptor 1 (bytes 54..71).
	hActive := clampMin1(width, 4095)
	vActive := clampMin1(height, 4095)
	const (
		hBlank = uint32(160)
		hFP    = uint32(48)
		hSync  = uint32(32)
		vBlank = uint32(45)
		vFP    = uint32(3)
		vSync  = uint32(7)
	)
	if refreshMHz == 0 {
		refreshMHz = 60000
	}
	clock10kHz := uint32((uint64(hActive+hBlank) * uint64(vActive+vBlank) * uint64(refreshMHz)) / 10_000_000)
	clock10kHz = clampMin1(clock10kHz, 0xffff)
	mmW := clampMin1(mmWidth, 4095)
	mmH := clampMin1(mmHeight, 4095)

	dtd := edid[54:72]
	put16(dtd, 0, uint16(clock10kHz))
	dtd[2] = byte(hActive & 0xff)
	dtd[3] = byte(hBlank & 0xff)
	dtd[4] = byte(((hActive>>8)&0x0f)<<4 | ((hBlank >> 8) & 0x0f))
	dtd[5] = byte(vActive & 0xff)
	dtd[6] = byte(vBlank & 0xff)
	dtd[7] = byte(((vActive>>8)&0x0f)<<4 | ((vBlank >> 8) & 0x0f))
	dtd[8] = byte(hFP & 0xff)
	dtd[9] = byte(hSync & 0xff)
	dtd[10] = byte(((vFP & 0x0f) << 4) | (vSync & 0x0f))
	dtd[11] = byte(((hFP>>8)&0x03)<<6 | ((hSync>>8)&0x03)<<4 | ((vFP>>4)&0x03)<<2 | ((vSync >> 4) & 0x03))
	dtd[12] = byte(mmW & 0xff)
	dtd[13] = byte(mmH & 0xff)
	dtd[14] = byte(((mmW>>8)&0x0f)<<4 | ((mmH >> 8) & 0x0f))
	dtd[17] = 0x1e // non-interlaced, digital separate, +HSync, +VSync

	// Descriptor 2 (bytes 72..89): Monitor Name "ASL Display".
	nameDesc := edid[72:90]
	nameDesc[3] = 0xfc
	copy(nameDesc[5:18], "ASL Display\n ")

	// Descriptor 3 (bytes 90..107): Display Range Limits.
	rangeDesc := edid[90:108]
	rangeDesc[3] = 0xfd
	rangeDesc[5] = 24  // min V-rate Hz
	rangeDesc[6] = 240 // max V-rate Hz
	rangeDesc[7] = 15  // min H-rate kHz
	rangeDesc[8] = 255 // max H-rate kHz
	rangeDesc[9] = 65  // max pixel clock (650 MHz / 10)
	rangeDesc[11] = 0x0a
	for i := 12; i < 18; i++ {
		rangeDesc[i] = 0x20
	}

	// Descriptor 4 (bytes 108..125): Dummy descriptor.
	edid[108+3] = 0x10

	var sum uint8
	for i := range 127 {
		sum += edid[i]
	}
	edid[127] = -sum
	return edid[:]
}

func s64ToU64(v int64) uint64 { return uint64(v) }

func clampMin1(v, hi uint32) uint32 {
	if v < 1 {
		return 1
	}
	if v > hi {
		return hi
	}
	return v
}
