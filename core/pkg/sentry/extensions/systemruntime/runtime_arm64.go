//go:build (linux || android) && arm64

// Package systemruntime 提供 APK assets 中的 guest 系统组件
// (经 gomobile asset API 加载为内存 blob,不落盘)。
package systemruntime

import (
	"fmt"
	"io"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"

	"golang.org/x/mobile/asset"
)

const (
	Box64Path     = "/usr/libexec/x64loader"
	LibrariesPath = "/usr/lib/x64loader"
	CachePath     = "/var/cache/x64loader"
	LicensesPath  = "/usr/share/doc/x64loader"
)

// 载荷本体在 core/src/main/assets/x64loader/(box64 官方成品与
// glibc 闭包、许可证、REVISION、SHA256SUMS);经 x/mobile/asset 读取。

// Open 打开一个载荷资产。调用进程须已 Seq.setContext(gomobile 上下文)。
// 无 JVM 的壳内测试(adb shell 里的 go test 二进制,asset.Open 必
// log.Fatalf)经 ROSETTA_X64LOADER_DIR 指向推送上设备的载荷目录逃生;
// 生产路径(APK 内)永不设置该变量。
func Open(name string) (asset.File, error) {
	if dir := os.Getenv("ROSETTA_X64LOADER_DIR"); dir != "" {
		return os.Open(filepath.Join(dir, name))
	}
	return asset.Open(path.Join("x64loader", name))
}

func ReadFile(name string) ([]byte, error) {
	f, err := Open(name)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	return io.ReadAll(f)
}

// ReadDir 以 SHA256SUMS 为清单(assets 无目录枚举 API),返回 dir 下的
// 文件名(不含子目录)。
func ReadDir(dir string) ([]string, error) {
	sums, err := ReadFile("SHA256SUMS")
	if err != nil {
		return nil, fmt.Errorf("systemruntime: 读清单: %w", err)
	}
	prefix := dir + "/"
	var names []string
	for _, line := range strings.Split(string(sums), "\n") {
		fields := strings.Fields(line)
		if len(fields) != 2 {
			continue
		}
		name := fields[1]
		if !strings.HasPrefix(name, prefix) {
			continue
		}
		rest := name[len(prefix):]
		if strings.Contains(rest, "/") {
			continue
		}
		names = append(names, rest)
	}
	sort.Strings(names)
	return names, nil
}
