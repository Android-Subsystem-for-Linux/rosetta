//go:build (linux || android) && arm64

package boot

import (
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/binfmt"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/x64rt"
)

// 魔数来自 Box64 官方的 binfmt 配置，匹配 x86_64 的 ELF64 可执行文件。
func installSystemFormats(registry *binfmt.Registry) error {
	return registry.SetSystemRule(binfmt.Rule{
		Name: "x64rt", Kind: binfmt.Magic,
		Pattern:     []byte{0x7f, 'E', 'L', 'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0x3e, 0},
		Mask:        []byte{0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xff},
		Interpreter: x64rt.RosettaPath,
	}, []string{
		"BOX64_RCFILE=" + x64rt.LibrariesPath + "/box64rc",
		"BOX64_DYNACACHE=1",
		"BOX64_DYNACACHE_FOLDER=" + x64rt.Box64CachePath,
	})
}
