//go:build (linux || android) && arm64

package boot

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/binfmt"
)

const (
	xta64BasePath  = mountspec.OptMountPath + "/xta64"
	xta64Loader    = xta64BasePath + "/boot"
	xta64Box64RC   = xta64BasePath + "/etc/box64rc"
	box64CachePath = "/var/cache/x64loader"
)

// 魔数来自 Box64 官方的 binfmt 配置，分别匹配 x86_64 (ELF64) 与 i386 (ELF32) 可执行文件。
func installSystemFormats(registry *binfmt.Registry) {
	env := []string{
		"BOX64_RCFILE=" + xta64Box64RC,
		"BOX64_DYNACACHE=1",
		"BOX64_DYNACACHE_FOLDER=" + box64CachePath,
	}
	registry.SetSystemRule(binfmt.Rule{
		Name: "xta64-x64", Kind: binfmt.Magic,
		Pattern:     []byte{0x7f, 'E', 'L', 'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0x3e, 0},
		Mask:        []byte{0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xff},
		Interpreter: xta64Loader,
	}, env)
	registry.SetSystemRule(binfmt.Rule{
		Name: "xta64-x86", Kind: binfmt.Magic,
		Pattern:     []byte{0x7f, 'E', 'L', 'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0x03, 0},
		Mask:        []byte{0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xff},
		Interpreter: xta64Loader,
	}, env)
}
