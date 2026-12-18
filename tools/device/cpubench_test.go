package main

import (
	"debug/elf"
	"encoding/binary"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func writeMinimalELF(t *testing.T, withInterp bool) string {
	t.Helper()
	const ehdrSize = 64
	const phdrSize = 56
	buf := make([]byte, ehdrSize+phdrSize)
	copy(buf[0:4], []byte{0x7f, 'E', 'L', 'F'})
	buf[elf.EI_CLASS] = byte(elf.ELFCLASS64)
	buf[elf.EI_DATA] = byte(elf.ELFDATA2LSB)
	buf[elf.EI_VERSION] = byte(elf.EV_CURRENT)
	binary.LittleEndian.PutUint16(buf[16:18], uint16(elf.ET_EXEC))
	binary.LittleEndian.PutUint16(buf[18:20], uint16(elf.EM_AARCH64))
	binary.LittleEndian.PutUint32(buf[20:24], uint32(elf.EV_CURRENT))
	binary.LittleEndian.PutUint64(buf[32:40], ehdrSize) // e_phoff
	binary.LittleEndian.PutUint16(buf[52:54], ehdrSize) // e_ehsize
	binary.LittleEndian.PutUint16(buf[54:56], phdrSize) // e_phentsize
	binary.LittleEndian.PutUint16(buf[56:58], 1)        // e_phnum

	progType := elf.PT_LOAD
	if withInterp {
		progType = elf.PT_INTERP
	}
	binary.LittleEndian.PutUint32(buf[ehdrSize:ehdrSize+4], uint32(progType))

	path := filepath.Join(t.TempDir(), "prog.elf")
	if err := os.WriteFile(path, buf, 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestIsStaticELF(t *testing.T) {
	staticPath := writeMinimalELF(t, false)
	static, err := isStaticELF(staticPath)
	if err != nil || !static {
		t.Fatalf("isStaticELF(static) = %v, %v; want true, nil", static, err)
	}

	dynamicPath := writeMinimalELF(t, true)
	static, err = isStaticELF(dynamicPath)
	if err != nil || static {
		t.Fatalf("isStaticELF(dynamic) = %v, %v; want false, nil", static, err)
	}
}

func TestCPUBenchNativeCommand(t *testing.T) {
	c := &cpubench{
		t:            &tool{mask: "c0"},
		d:            &device{dir: "/data/local/tmp/test"},
		staticNative: map[string]bool{"7zz": true, "coremark": false},
	}

	staticCmd := c.command("native", "7zz")
	if strings.Contains(staticCmd, "ld-linux-aarch64.so.1") {
		t.Fatalf("static native command must not invoke ld-linux: %s", staticCmd)
	}
	if !strings.Contains(staticCmd, "./bin/7zz-aarch64") {
		t.Fatalf("static native command missing direct binary invocation: %s", staticCmd)
	}

	dynamicCmd := c.command("native", "coremark")
	if !strings.Contains(dynamicCmd, "ref/lib/ld-linux-aarch64.so.1") {
		t.Fatalf("dynamic native command must invoke ld-linux: %s", dynamicCmd)
	}
	if !strings.Contains(dynamicCmd, "bin/coremark-aarch64") {
		t.Fatalf("dynamic native command missing binary path: %s", dynamicCmd)
	}
}
