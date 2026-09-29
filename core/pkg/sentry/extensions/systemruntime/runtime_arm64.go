//go:build (linux || android) && arm64

// Package systemruntime 提供嵌入单个 Go 二进制的 guest 系统组件。
package systemruntime

import (
	"embed"
	"io/fs"
)

const (
	Box64Path     = "/usr/libexec/x64loader"
	LibrariesPath = "/usr/lib/x64loader"
	CachePath     = "/var/cache/x64loader"
	LicensesPath  = "/usr/share/doc/x64loader"
)

// 这些文件由固定官方 Box64 节点和标准 Linux 发行版构建任务生成。
//
//go:embed assets/box64 assets/lib/* assets/licenses/* assets/SHA256SUMS assets/REVISION
var files embed.FS

func Open(path string) (fs.File, error)          { return files.Open("assets/" + path) }
func ReadDir(path string) ([]fs.DirEntry, error) { return files.ReadDir("assets/" + path) }
func ReadFile(path string) ([]byte, error)       { return files.ReadFile("assets/" + path) }
