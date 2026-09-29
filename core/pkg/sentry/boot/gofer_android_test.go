//go:build android && arm64

package boot

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/systemruntime"
	"github.com/LukeXeon/rosetta/core/pkg/workers/gofer"
)

// TestStageGoferThroughAttachMounts 验证新 gofer 的 attachMounts 全链:
// 挂载类型、树外 xattr、内嵌 box64 可见、宿主 rootfs 零写入。
func TestStageGoferThroughAttachMounts(t *testing.T) {
	root := t.TempDir()
	filePath := root + "/hello"
	if err := os.WriteFile(filePath, []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	dbFile := filepath.Join(t.TempDir(), "rosetta.db")
	worker, err := gofer.Boot("boot-c", dbFile)
	if err != nil {
		t.Fatal(err)
	}
	defer worker.Stop()
	sources, _ := json.Marshal([]map[string]any{
		{"path": root, "readOnly": false},
		{"path": filePath, "readOnly": false},
	})
	reply, err := worker.AttachMounts(string(sources))
	if err != nil {
		t.Fatal(err)
	}
	var items []struct {
		FD     int  `json:"fd"`
		IsFile bool `json:"isFile"`
	}
	if err := json.Unmarshal([]byte(reply), &items); err != nil {
		t.Fatal(err)
	}
	if len(items) != 2 || items[0].IsFile || !items[1].IsFile {
		t.Fatalf("gofer 挂载类型错误: %+v", items)
	}
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/", Args: []string{"/hello"}},
		Root:    &specs.Root{Path: root},
		Mounts:  []specs.Mount{{Type: "bind", Source: filePath, Destination: "/bound-hello"}},
	}
	runtime, err := New(bootProbePlatform{}, spec, 1)
	if err != nil {
		t.Fatal(err)
	}
	defer runtime.Close()
	var stdio [3]int
	for i := range stdio {
		stdio[i], err = unix.Open("/dev/null", unix.O_RDWR|unix.O_CLOEXEC, 0)
		if err != nil {
			t.Fatal(err)
		}
		defer unix.Close(stdio[i])
	}
	mounts := []GoferMount{
		{FD: items[0].FD, IsFile: false},
		{FD: items[1].FD, IsFile: true},
	}
	if err := runtime.Stage("boot-c", mounts, stdio); err != nil {
		t.Fatal(err)
	}
	kctx := runtime.Kernel.SupervisorContext()
	rootDentry := runtime.rootMount.Root(kctx)
	defer rootDentry.DecRef(kctx)
	for _, path := range []string{"/hello", "/bound-hello"} {
		file, err := runtime.Kernel.VFS().OpenAt(kctx, runtime.SetupCreds,
			&vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse(path)},
			&vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatalf("打开 %s: %v", path, err)
		}
		var content [7]byte
		n, err := file.PRead(kctx, usermem.BytesIOSequence(content[:]), 0, vfs.ReadOptions{})
		file.DecRef(kctx)
		if err != nil || n != 7 || string(content[:]) != "rosetta" {
			t.Fatalf("读取 %s: %q %d %v", path, content, n, err)
		}
	}
	xattrPath := &vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse("/bound-hello")}
	if err := runtime.Kernel.VFS().SetXattrAt(kctx, runtime.SetupCreds, xattrPath,
		&vfs.SetXattrOptions{Name: "user.rosetta", Value: "through-gofer"}); err != nil {
		t.Fatalf("树外 xattr 写入失败: %v", err)
	}
	value, err := runtime.Kernel.VFS().GetXattrAt(kctx, runtime.SetupCreds, xattrPath,
		&vfs.GetXattrOptions{Name: "user.rosetta", Size: 128})
	if err != nil || value != "through-gofer" {
		t.Fatalf("树外 xattr 读回失败: %q %v", value, err)
	}
	guestOnly := &vfs.PathOperation{Root: rootDentry, Start: rootDentry,
		Path: fspath.Parse("/overlay-only")}
	created, err := runtime.Kernel.VFS().OpenAt(kctx, runtime.SetupCreds, guestOnly,
		&vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_EXCL | linux.O_WRONLY, Mode: 0o644})
	if err != nil {
		t.Fatal(err)
	}
	_, err = created.Write(kctx, usermem.BytesIOSequence([]byte("guest")), vfs.WriteOptions{})
	created.DecRef(kctx)
	if err != nil {
		t.Fatal(err)
	}
	box64 := &vfs.PathOperation{Root: rootDentry, Start: rootDentry,
		Path: fspath.Parse(systemruntime.Box64Path)}
	if stat, err := runtime.Kernel.VFS().StatAt(kctx, runtime.SetupCreds, box64,
		&vfs.StatOptions{Mask: linux.STATX_TYPE | linux.STATX_SIZE}); err != nil || stat.Size == 0 {
		t.Fatalf("内嵌 Box64 未在 guest 可见: %+v, %v", stat, err)
	}
	for _, hostPath := range []string{root + "/overlay-only", root + systemruntime.Box64Path} {
		if _, err := os.Stat(hostPath); !os.IsNotExist(err) {
			t.Fatalf("guest 内存文件写入了宿主 rootfs %q: %v", hostPath, err)
		}
	}
}
