//go:build (linux || android) && arm64

package boot

import (
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/binfmt"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/xta64"
)

// 魔数来自 Box64 官方的 binfmt 配置，匹配 x86_64 的 ELF64 可执行文件。
func installSystemFormats(registry *binfmt.Registry) {
	registry.SetSystemRule(binfmt.Rule{
		Name: "xta64", Kind: binfmt.Magic,
		Pattern:     []byte{0x7f, 'E', 'L', 'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0x3e, 0},
		Mask:        []byte{0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xff},
		Interpreter: xta64.LoaderPath,
	}, []string{
		"BOX64_RCFILE=" + xta64.ConfigPath,
		"BOX64_DYNACACHE=1",
		"BOX64_DYNACACHE_FOLDER=" + xta64.Box64CachePath,
	})
}
