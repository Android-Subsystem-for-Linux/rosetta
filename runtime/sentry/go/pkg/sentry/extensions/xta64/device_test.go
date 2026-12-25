//go:build (linux || android) && arm64

package xta64

import (
	"encoding/binary"
	"math"
	"testing"
)

func makeValidConfig(isa uint32) []byte {
	cfg := make([]byte, ConfigSize)
	binary.LittleEndian.PutUint32(cfg[ConfigISA:], isa)
	binary.LittleEndian.PutUint16(cfg[ConfigNaNMode:], 0)
	binary.LittleEndian.PutUint16(cfg[ConfigRoundMode:], 0)
	binary.LittleEndian.PutUint64(cfg[ConfigBridgeCache:], BridgeCacheAlign)
	return cfg
}

func TestValidConfigISABits(t *testing.T) {
	for _, tc := range []struct {
		name string
		isa  uint32
		want bool
	}{
		{name: "x64", isa: ISAX64, want: true},
		{name: "x86", isa: ISAX86, want: true},
		{name: "x64_and_x86", isa: ISAX64 | ISAX86, want: true},
		{name: "zero", isa: 0, want: false},
		{name: "unknown_bit", isa: 1 << 3, want: false},
		{name: "x64_with_unknown_bit", isa: ISAX64 | (1 << 7), want: false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			got := validConfig(makeValidConfig(tc.isa))
			if got != tc.want {
				t.Fatalf("validConfig(isa=%#x) = %v, want %v", tc.isa, got, tc.want)
			}
		})
	}
}

func TestValidConfigBounds(t *testing.T) {
	cfg := makeValidConfig(ISAX64 | ISAX86)
	binary.LittleEndian.PutUint16(cfg[ConfigNaNMode:], NaNModes)
	if validConfig(cfg) {
		t.Fatal("accepted out-of-range NaNMode")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	binary.LittleEndian.PutUint16(cfg[ConfigRoundMode:], RoundModes)
	if validConfig(cfg) {
		t.Fatal("accepted out-of-range RoundMode")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	binary.LittleEndian.PutUint64(cfg[ConfigBridgeCache:], BridgeCacheAlign+8)
	if validConfig(cfg) {
		t.Fatal("accepted misaligned BridgeCache")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	binary.LittleEndian.PutUint64(cfg[ConfigBridgeCache:], math.MaxUint64-BridgeCacheAlign+1)
	if validConfig(cfg) {
		t.Fatal("accepted overflowing BridgeCache")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	binary.LittleEndian.PutUint16(cfg[ConfigSyscallMap:], SyscallMax+1)
	if validConfig(cfg) {
		t.Fatal("accepted out-of-range syscall map slot")
	}

	cfg = makeValidConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeBitmap:], NativeCodeBitmapAlign)
	if !validConfig(cfg) {
		t.Fatal("rejected valid NativeCodeBitmap")
	}

	cfg = makeValidConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeBitmap:], NativeCodeBitmapAlign+8)
	if validConfig(cfg) {
		t.Fatal("accepted misaligned NativeCodeBitmap")
	}

	cfg = makeValidConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeBitmap:], math.MaxUint64-NativeCodeBitmapAlign+1)
	if validConfig(cfg) {
		t.Fatal("accepted overflowing NativeCodeBitmap")
	}

	cfg = makeValidConfig(ISAX86)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeBitmap:], NativeCodeBitmapAlign)
	if validConfig(cfg) {
		t.Fatal("accepted NativeCodeBitmap without ISAX64")
	}
}
