//go:build (linux || android) && arm64

package xta64

import (
	"bytes"
	"encoding/binary"
	"errors"
	"math"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
)

func makeValidConfig(isa uint32) []byte {
	cfg := make([]byte, ConfigSize)
	binary.LittleEndian.PutUint32(cfg[ConfigISA:], isa)
	binary.LittleEndian.PutUint64(cfg[ConfigBridgeCache:], BridgeCacheAlign)
	return cfg
}

func makeBitmapConfig(isa uint32) []byte {
	cfg := make([]byte, ConfigSize)
	binary.LittleEndian.PutUint32(cfg[ConfigISA:], isa)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeBitmap:], NativeCodeBitmapAlign)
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
	binary.LittleEndian.PutUint32(cfg[ConfigFlags:], 1)
	if validConfig(cfg) {
		t.Fatal("accepted non-zero Flags")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	cfg[ConfigNaNMode] = NaNModes
	if validConfig(cfg) {
		t.Fatal("accepted out-of-range NaNMode")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	cfg[ConfigRoundMode] = RoundModes
	if validConfig(cfg) {
		t.Fatal("accepted out-of-range RoundMode")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	cfg[ConfigTSOMode] = TSOModes
	if validConfig(cfg) {
		t.Fatal("accepted out-of-range TSOMode")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	cfg[ConfigPad] = 1
	if validConfig(cfg) {
		t.Fatal("accepted non-zero Pad")
	}

	cfg = makeValidConfig(ISAX64 | ISAX86)
	binary.LittleEndian.PutUint32(cfg[ConfigCPUFeatures:], ^uint32(CPUFeaturesMask))
	if validConfig(cfg) {
		t.Fatal("accepted unknown CPUFeatures bit")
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
}

func TestValidConfigBitmapAndVALimit(t *testing.T) {
	cfg := makeBitmapConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeVALimit:], 0x10000)
	if !validConfig(cfg) {
		t.Fatal("rejected valid NativeCodeBitmap with VALimit")
	}

	cfg = makeBitmapConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeVALimit:], 0x10001)
	if validConfig(cfg) {
		t.Fatal("accepted misaligned NativeCodeVALimit")
	}

	cfg = makeValidConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigBridgeCache:], 0)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeVALimit:], 0x10000)
	if validConfig(cfg) {
		t.Fatal("accepted NativeCodeVALimit without NativeCodeBitmap")
	}

	cfg = makeBitmapConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigBridgeCache:], BridgeCacheAlign)
	if validConfig(cfg) {
		t.Fatal("accepted BridgeCache together with NativeCodeBitmap")
	}

	cfg = makeBitmapConfig(ISAX64)
	binary.LittleEndian.PutUint16(cfg[ConfigSyscallMap+39*2:], 173)
	if validConfig(cfg) {
		t.Fatal("accepted non-zero SyscallMap together with NativeCodeBitmap")
	}

	cfg = makeBitmapConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeBitmap:], NativeCodeBitmapAlign+8)
	if validConfig(cfg) {
		t.Fatal("accepted misaligned NativeCodeBitmap")
	}

	cfg = makeBitmapConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeBitmap:], math.MaxUint64-NativeCodeBitmapAlign+1)
	if validConfig(cfg) {
		t.Fatal("accepted overflowing NativeCodeBitmap")
	}

	cfg = makeBitmapConfig(ISAX86)
	if validConfig(cfg) {
		t.Fatal("accepted NativeCodeBitmap without ISAX64")
	}
}

func TestImage16KiBLayoutAndTranslate(t *testing.T) {
	if ImageSize != 16384 || ImageConfig != 4096 {
		t.Fatalf("unexpected image geometry: size=%d config=%d", ImageSize, ImageConfig)
	}
	memfd, err := unix.MemfdCreate("xta64-image-test", unix.MFD_CLOEXEC)
	if err != nil {
		t.Fatalf("MemfdCreate: %v", err)
	}
	cfg := makeBitmapConfig(ISAX64)
	binary.LittleEndian.PutUint64(cfg[ConfigNativeCodeVALimit:], 0x10000)

	fd := &imageFD{}
	fd.file.InitRefs()
	if err := fd.backing.init(memfd, cfg); err != nil {
		_ = unix.Close(memfd)
		t.Fatalf("backing.init: %v", err)
	}
	defer func() {
		if err := fd.backing.Close(); err != nil {
			t.Errorf("backing.Close: %v", err)
		}
	}()

	if len(fd.backing.bytes) != ImageSize {
		t.Fatalf("mapped image len = %d, want %d", len(fd.backing.bytes), ImageSize)
	}
	if !bytes.Equal(fd.backing.bytes[ImageConfig:ImageConfig+ConfigSize], cfg) {
		t.Fatal("config bytes at ImageConfig mismatch")
	}

	opts := memmap.MMapOpts{Length: ImageSize, Offset: 0, Perms: hostarch.ReadExecute, MaxPerms: hostarch.AnyAccess}
	if err := fd.ConfigureMMap(nil, &opts); err != nil {
		t.Fatalf("ConfigureMMap(16KiB RX) failed: %v", err)
	}
	if opts.MaxPerms != hostarch.ReadExecute {
		t.Fatalf("ConfigureMMap MaxPerms = %v, want ReadExecute", opts.MaxPerms)
	}
	if err := fd.ConfigureMMap(nil, &memmap.MMapOpts{Length: 4096, Offset: 0, Perms: hostarch.ReadExecute, MaxPerms: hostarch.ReadExecute}); err != nil {
		t.Fatalf("ConfigureMMap(4KiB RX) failed: %v", err)
	}
	if err := fd.ConfigureMMap(nil, &memmap.MMapOpts{Length: ImageSize + 4096, Offset: 0, Perms: hostarch.ReadExecute}); !errors.Is(err, linuxerr.EINVAL) {
		t.Fatalf("ConfigureMMap(>ImageSize) = %v, want EINVAL", err)
	}
	if err := fd.ConfigureMMap(nil, &memmap.MMapOpts{Length: ImageSize, Offset: 0, Perms: hostarch.Write}); !errors.Is(err, linuxerr.EACCES) {
		t.Fatalf("ConfigureMMap(Write) = %v, want EACCES", err)
	}

	ts, err := fd.Translate(nil, memmap.MappableRange{Start: 0, End: 4096}, memmap.MappableRange{Start: 0, End: ImageSize}, hostarch.ReadExecute)
	if err != nil {
		t.Fatalf("Translate(4KiB req, 16KiB opt) failed: %v", err)
	}
	if len(ts) != 1 || ts[0].Source != (memmap.MappableRange{Start: 0, End: ImageSize}) || ts[0].Offset != 0 || ts[0].Perms != hostarch.ReadExecute {
		t.Fatalf("unexpected translation: %+v", ts)
	}
	var busErr *memmap.BusError
	if _, err := fd.Translate(nil, memmap.MappableRange{Start: 0, End: ImageSize + 4096}, memmap.MappableRange{Start: 0, End: ImageSize + 4096}, hostarch.ReadExecute); !errors.As(err, &busErr) || !errors.Is(busErr.Err, linuxerr.EFAULT) {
		t.Fatalf("Translate(>ImageSize) = %v, want BusError(EFAULT)", err)
	}
	if _, err := fd.Translate(nil, memmap.MappableRange{Start: 0, End: 4096}, memmap.MappableRange{Start: 0, End: 4096}, hostarch.Write); !errors.Is(err, linuxerr.EACCES) {
		t.Fatalf("Translate(Write) = %v, want EACCES", err)
	}
}
