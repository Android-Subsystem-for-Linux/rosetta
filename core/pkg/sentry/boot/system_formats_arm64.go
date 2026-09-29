//go:build (linux || android) && arm64

package boot

import (
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/binfmt"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/systemruntime"
)

// 魔数来自 Box64 官方的 binfmt 配置，匹配 x86_64 的 ELF64 可执行文件。
func installSystemFormats(registry *binfmt.Registry) error {
	return registry.SetSystemRule(binfmt.Rule{
		Name: "x64loader", Kind: binfmt.Magic,
		Pattern:     []byte{0x7f, 'E', 'L', 'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0x3e, 0},
		Mask:        []byte{0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xff, 0xff, 0xff},
		Interpreter: systemruntime.Box64Path,
	}, []string{
		"BOX64_RCFILE=" + systemruntime.LibrariesPath + "/box64rc",
		"BOX64_DYNACACHE=1",
		"BOX64_DYNACACHE_FOLDER=" + systemruntime.CachePath,
		// 打包的 glibc 不在 ld.so 默认搜索路径内;只对解释器进程注入。
		"LD_LIBRARY_PATH=" + systemruntime.LibrariesPath,
	})
}
