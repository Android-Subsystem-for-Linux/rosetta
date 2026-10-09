//go:build android && arm64

package boot

import (
	"database/sql"
	"encoding/json"
	"errors"
	"os"
	"strings"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"

	"github.com/LukeXeon/rosetta/core/pkg/roles/gofer"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/filemetadata"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/systemruntime"
)

// TestStageGoferThroughAttachMounts 验证新 gofer 的 attachMounts 全链:
// 挂载类型、统一元数据、运行资源只读绑定与宿主数据写入。
func TestStageGoferThroughAttachMounts(t *testing.T) {
	root := t.TempDir()
	filePath := root + "/hello"
	if err := os.WriteFile(filePath, []byte("rosetta"), 0o644); err != nil {
		t.Fatal(err)
	}
	service, err := gofer.Boot()
	if err != nil {
		t.Fatal(err)
	}
	defer service.Stop()
	spec := &specs.Spec{
		Version: "1.0.2",
		Process: &specs.Process{User: specs.User{UID: 0, GID: 0}, Cwd: "/", Args: []string{"/hello"}},
		Root:    &specs.Root{Path: root},
		Mounts:  []specs.Mount{{Type: "bind", Source: filePath, Destination: "/bound-hello"}},
	}
	sources := []map[string]any{{"path": root, "readOnly": false}}
	for _, mount := range spec.Mounts {
		if mount.Type == "bind" {
			sources = append(sources, map[string]any{"path": mount.Source, "readOnly": mount.Destination != "/bound-hello"})
		}
	}
	encoded, err := json.Marshal(sources)
	if err != nil {
		t.Fatal(err)
	}
	reply, err := service.AttachMounts(string(encoded))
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
		t.Fatalf("gofer mount types: %+v", items)
	}
	mounts := make([]GoferMount, 0, len(items))
	for _, item := range items {
		mounts = append(mounts, GoferMount{FD: item.FD, IsFile: item.IsFile})
		defer func() { _ = unix.Close(item.FD) }()
	}
	dbFile := t.TempDir() + "/rosetta.db"
	metadata, err := filemetadata.Open(dbFile, "boot-c")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = metadata.Close() }()
	runtime, err := New(bootProbePlatform{}, spec, 1, nil, assets.New(), metadata)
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
		defer func() { _ = unix.Close(stdio[i]) }()
	}
	if err := runtime.Stage("boot-c", mounts, stdio); err != nil {
		t.Fatal(err)
	}
	kctx := vfs.WithMountNamespace(runtime.Kernel.SupervisorContext(), runtime.rootMount)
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
	maximum := strings.Repeat("x", linux.XATTR_SIZE_MAX)
	if err := runtime.Kernel.VFS().SetXattrAt(kctx, runtime.SetupCreds, xattrPath, &vfs.SetXattrOptions{Name: "user.maximum", Value: maximum}); err != nil {
		t.Fatal(err)
	}
	if value, err := runtime.Kernel.VFS().GetXattrAt(kctx, runtime.SetupCreds, xattrPath, &vfs.GetXattrOptions{Name: "user.maximum", Size: linux.XATTR_SIZE_MAX}); err != nil || value != maximum {
		t.Fatalf("64KiB local xattr: %d %v", len(value), err)
	}
	if err := runtime.Kernel.VFS().SetStatAt(kctx, runtime.SetupCreds, xattrPath, &vfs.SetStatOptions{Stat: linux.Statx{Mask: linux.STATX_MODE | linux.STATX_UID | linux.STATX_GID, Mode: 0o400, UID: 42, GID: 43}, ClearPrivs: true}); err != nil {
		t.Fatal(err)
	}
	for _, name := range []string{"/hello", "/bound-hello"} {
		target := &vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse(name)}
		stat, err := runtime.Kernel.VFS().StatAt(kctx, runtime.SetupCreds, target, &vfs.StatOptions{})
		if err != nil || stat.UID != 42 || stat.GID != 43 || stat.Mode&0o7777 != 0o400 {
			t.Fatalf("virtual alias %s: %+v %v", name, stat, err)
		}
	}
	hostInfo, err := os.Stat(filePath)
	if err != nil || hostInfo.Mode().Perm() != 0o644 {
		t.Fatalf("virtual chmod changed host mode: %v %v", hostInfo, err)
	}
	named := auth.NewUserCredentials(1234, 1234, nil, nil, runtime.UserNS)
	denied, err := runtime.Kernel.VFS().OpenAt(kctx, named, xattrPath, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if denied != nil {
		denied.DecRef(kctx)
	}
	if !linuxerr.Equals(linuxerr.EACCES, err) {
		t.Fatalf("virtual permission denial: %v", err)
	}
	mask := vfs.MayRead
	acl := &vfs.PosixACL{UGOPerms: 0o400, Mask: &mask, Users: []vfs.ACLUser{{UID: 1234, Perms: vfs.MayRead}}}
	if _, _, err := runtime.Kernel.VFS().SetPosixACLAt(kctx, runtime.SetupCreds, xattrPath, vfs.AccessACL, acl, true); err != nil {
		t.Fatal(err)
	}
	allowed, err := runtime.Kernel.VFS().OpenAt(kctx, named, xattrPath, &vfs.OpenOptions{Flags: linux.O_RDONLY})
	if err != nil {
		t.Fatalf("named ACL authorization: %v", err)
	}
	allowed.DecRef(kctx)
	// Restore ordinary guest ownership for the remaining direct-write probe.
	if err := runtime.Kernel.VFS().SetStatAt(kctx, runtime.SetupCreds, xattrPath, &vfs.SetStatOptions{Stat: linux.Statx{Mask: linux.STATX_MODE | linux.STATX_UID | linux.STATX_GID, Mode: 0o644, UID: 0, GID: 0}, ClearPrivs: true}); err != nil {
		t.Fatal(err)
	}
	guestOnly := &vfs.PathOperation{Root: rootDentry, Start: rootDentry,
		Path: fspath.Parse("/host-created")}
	created, err := runtime.Kernel.VFS().OpenAt(kctx, runtime.SetupCreds, guestOnly,
		&vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_EXCL | linux.O_RDWR, Mode: 0o644})
	if err != nil {
		t.Fatal(err)
	}
	_, err = created.Write(kctx, usermem.BytesIOSequence([]byte("guest")), vfs.WriteOptions{})
	if err != nil {
		created.DecRef(kctx)
		t.Fatal(err)
	}
	defer created.DecRef(kctx)
	if data, err := os.ReadFile(root + "/host-created"); err != nil || string(data) != "guest" {
		t.Fatalf("direct host write: %q %v", data, err)
	}
	caps := (&linux.VfsCapData{MagicEtc: linux.VFS_CAP_REVISION_2 | linux.VFS_CAP_FLAGS_EFFECTIVE}).ToString()
	for _, truncate := range []bool{false, true} {
		if err := created.SetXattr(kctx, &vfs.SetXattrOptions{Name: linux.XATTR_SECURITY_CAPABILITY, Value: caps}); err != nil {
			t.Fatal(err)
		}
		if err := created.SetStat(kctx, vfs.SetStatOptions{Stat: linux.Statx{Mask: linux.STATX_MODE, Mode: 0o4755}}); err != nil {
			t.Fatal(err)
		}
		if truncate {
			if err := created.SetStat(kctx, vfs.SetStatOptions{Stat: linux.Statx{Mask: linux.STATX_SIZE, Size: 0}, ClearPrivs: true}); err != nil {
				t.Fatal(err)
			}
		} else {
			if _, err := created.PWrite(kctx, usermem.BytesIOSequence([]byte("x")), 0, vfs.WriteOptions{}); err != nil {
				t.Fatal(err)
			}
		}
		if _, err := created.GetXattr(kctx, &vfs.GetXattrOptions{Name: linux.XATTR_SECURITY_CAPABILITY, Size: 100}); !linuxerr.Equals(linuxerr.ENODATA, err) {
			t.Fatalf("privilege retained after data change: %v", err)
		}
		stat, err := created.Stat(kctx, vfs.StatOptions{})
		if err != nil || stat.Mode&linux.S_ISUID != 0 {
			t.Fatalf("SUID retained after data change: %+v %v", stat, err)
		}
	}
	replacement := &vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse("/renamed")}
	if err := runtime.Kernel.VFS().RenameAt(kctx, runtime.SetupCreds, guestOnly, replacement, &vfs.RenameOptions{}); err != nil {
		t.Fatal(err)
	}
	if err := runtime.Kernel.VFS().SetXattrAt(kctx, runtime.SetupCreds, replacement, &vfs.SetXattrOptions{Name: "user.open", Value: "retained"}); err != nil {
		t.Fatal(err)
	}
	aliasPath := &vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse("/hardlink")}
	// Compare linkat permission on the known test directory. Host compatibility
	// resolves the guest parent; its path traversal is tested in hostcompat.
	parentFD, nativeLinkErr := unix.Open(root, unix.O_PATH|unix.O_DIRECTORY|unix.O_CLOEXEC|unix.O_NOFOLLOW, 0)
	if nativeLinkErr == nil {
		defer func() { _ = unix.Close(parentFD) }()
		nativeLinkErr = unix.Linkat(parentFD, "renamed", parentFD, "native-link-probe", 0)
	}
	if nativeLinkErr == nil {
		if err := os.Remove(root + "/native-link-probe"); err != nil {
			t.Fatal(err)
		}
	}
	guestLinkErr := runtime.Kernel.VFS().LinkAt(kctx, runtime.SetupCreds, replacement, aliasPath)
	if nativeLinkErr == nil {
		if guestLinkErr != nil {
			t.Fatal(guestLinkErr)
		}
	} else {
		if !errors.Is(guestLinkErr, nativeLinkErr) {
			t.Fatalf("host hardlink denial changed: host=%v guest=%v", nativeLinkErr, guestLinkErr)
		}
		t.Logf("host domain denies hardlink; guest preserves it: %v", guestLinkErr)
	}
	if err := runtime.Kernel.VFS().UnlinkAt(kctx, runtime.SetupCreds, replacement); err != nil {
		t.Fatal(err)
	}
	if guestLinkErr == nil {
		if value, err := runtime.Kernel.VFS().GetXattrAt(kctx, runtime.SetupCreds, aliasPath, &vfs.GetXattrOptions{Name: "user.open", Size: 100}); err != nil || value != "retained" {
			t.Fatalf("hardlink metadata retired early: %q %v", value, err)
		}
		if err := runtime.Kernel.VFS().UnlinkAt(kctx, runtime.SetupCreds, aliasPath); err != nil {
			t.Fatal(err)
		}
	}
	if value, err := created.GetXattr(kctx, &vfs.GetXattrOptions{Name: "user.open", Size: 100}); err != nil || value != "retained" {
		t.Fatalf("open unlinked metadata: %q %v", value, err)
	}
	database, err := sql.Open("sqlite", dbFile)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = database.Close() }()
	// Inject insertion failure independently of inherited permission bits.
	if _, err := database.Exec("CREATE TRIGGER reject_create BEFORE INSERT ON file_inodes BEGIN SELECT RAISE(FAIL,'registration failure'); END"); err != nil {
		t.Fatal(err)
	}
	for _, directory := range []bool{false, true} {
		target := &vfs.PathOperation{Root: rootDentry, Start: rootDentry, Path: fspath.Parse("/registration-failure")}
		var err error
		if directory {
			err = runtime.Kernel.VFS().MkdirAt(kctx, runtime.SetupCreds, target, &vfs.MkdirOptions{Mode: 0o666})
		} else {
			fd, openErr := runtime.Kernel.VFS().OpenAt(kctx, runtime.SetupCreds, target, &vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_EXCL | linux.O_WRONLY, Mode: 0o666})
			if fd != nil {
				fd.DecRef(kctx)
			}
			err = openErr
		}
		if err == nil {
			stat, statErr := runtime.Kernel.VFS().StatAt(kctx, runtime.SetupCreds, target, &vfs.StatOptions{})
			t.Fatalf("failed metadata registration accepted: directory=%t mode=%#o stat=%v", directory, stat.Mode, statErr)
		}
		if _, err := os.Stat(root + "/registration-failure"); !os.IsNotExist(err) {
			t.Fatalf("created node survived failed registration, directory=%t: %v", directory, err)
		}
	}
	box64 := &vfs.PathOperation{Root: rootDentry, Start: rootDentry,
		Path: fspath.Parse(systemruntime.Box64Path)}
	if stat, err := runtime.Kernel.VFS().StatAt(kctx, runtime.SetupCreds, box64,
		&vfs.StatOptions{Mask: linux.STATX_TYPE | linux.STATX_SIZE}); err != nil || stat.Size == 0 {
		t.Fatalf("内嵌 Box64 未在 guest 可见: %+v, %v", stat, err)
	}
	if _, err := os.Stat(root + "/renamed"); !os.IsNotExist(err) {
		t.Fatalf("unlink did not reach original host inode: %v", err)
	}
	if info, err := os.Stat(root + systemruntime.Box64Path); err == nil {
		if !info.IsDir() {
			t.Fatal("resource bytes reached the host root")
		}
		entries, err := os.ReadDir(root + systemruntime.Box64Path)
		if err != nil || len(entries) != 0 {
			t.Fatalf("host mountpoint is not empty: %v %v", entries, err)
		}
	} else if !os.IsNotExist(err) {
		t.Fatal(err)
	}
}
