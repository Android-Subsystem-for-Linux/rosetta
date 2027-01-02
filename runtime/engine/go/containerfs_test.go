package engine

import (
	"bytes"
	"context"
	"errors"
	"io"
	"os"
	"path/filepath"
	"testing"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/containerd/errdefs"
	"github.com/moby/moby/v2/daemon/snapshotter"
	"google.golang.org/protobuf/proto"
)

type stubArchiveHost struct {
	Host
	statResp    *hostedpb.PathStat
	readResp    *hostedpb.FileContent
	readMax     int64
	archiveData []byte
	archiveRes  *hostedpb.FileOpResult
	extractRes  *hostedpb.FileOpResult
	extracted   []byte
	extractOpts *hostedpb.ExtractOptions
	rejectEarly bool
}

func (h *stubArchiveHost) StatPath(_ context.Context, _, _ string) ([]byte, error) {
	return proto.Marshal(h.statResp)
}

func (h *stubArchiveHost) ReadPath(_ context.Context, _, _ string, maxBytes int64) ([]byte, error) {
	h.readMax = maxBytes
	return proto.Marshal(h.readResp)
}

func (h *stubArchiveHost) ArchivePath(_ context.Context, _, _ string, outputFD int64) ([]byte, error) {
	f := os.NewFile(uintptr(outputFD), "stub-out")
	if len(h.archiveData) > 0 {
		_, _ = f.Write(h.archiveData)
	}
	_ = f.Close()
	return proto.Marshal(h.archiveRes)
}

func (h *stubArchiveHost) ExtractToDir(_ context.Context, _, _ string, options []byte, inputFD int64) ([]byte, error) {
	f := os.NewFile(uintptr(inputFD), "stub-in")
	var opts hostedpb.ExtractOptions
	if err := proto.Unmarshal(options, &opts); err != nil {
		_ = f.Close()
		return nil, err
	}
	h.extractOpts = &opts
	if !h.rejectEarly {
		data, _ := io.ReadAll(f)
		h.extracted = data
	}
	_ = f.Close()
	return proto.Marshal(h.extractRes)
}

func TestContainerFSRunningArchiveAndExtractPipes(t *testing.T) {
	host := &stubArchiveHost{}
	rt := &taskRuntime{
		tasks: map[string]*task{
			"moby:c1": {id: "c1", container: "moby:c1"},
		},
	}
	fs := &containerFS{runtime: rt, sentry: host}

	// StatPath NOT_FOUND maps to os.ErrNotExist.
	host.statResp = &hostedpb.PathStat{
		Result: &hostedpb.PathStat_Error{
			Error: &hostedpb.FileOpResult{
				Status: hostedpb.FileStatus_FILE_STATUS_NOT_FOUND,
				Error:  "no such file or directory",
			},
		},
	}
	if _, err := fs.StatPath(context.Background(), "c1", true, nil, nil, "/missing"); !errors.Is(err, os.ErrNotExist) || !os.IsNotExist(err) {
		t.Fatalf("StatPath missing = %v, want both errors.Is(..., os.ErrNotExist) and os.IsNotExist", err)
	}

	// ArchivePath streams payload across the pipe.
	payload := bytes.Repeat([]byte("tar-chunk-"), 16*1024)
	host.archiveData = payload
	host.archiveRes = &hostedpb.FileOpResult{Status: hostedpb.FileStatus_FILE_STATUS_OK}
	var out bytes.Buffer
	if err := fs.ArchivePath(context.Background(), "c1", true, nil, nil, "/etc/passwd", &out); err != nil {
		t.Fatalf("ArchivePath: %v", err)
	}
	if !bytes.Equal(out.Bytes(), payload) {
		t.Fatalf("ArchivePath bytes len=%d, want %d", out.Len(), len(payload))
	}

	// ExtractToDir streams large tar across the pipe and forwards options.
	uid, gid := 1000, 1001
	host.extractRes = &hostedpb.FileOpResult{Status: hostedpb.FileStatus_FILE_STATUS_OK}
	if err := fs.ExtractToDir(context.Background(), "c1", true, nil, nil, false, "/tmp", snapshotter.ExtractOptions{
		AllowOverwriteDirWithFile: true,
		ChownUID:                  &uid,
		ChownGID:                  &gid,
	}, bytes.NewReader(payload)); err != nil {
		t.Fatalf("ExtractToDir: %v", err)
	}
	if !bytes.Equal(host.extracted, payload) {
		t.Fatalf("ExtractToDir received len=%d, want %d", len(host.extracted), len(payload))
	}
	if !host.extractOpts.GetAllowOverwriteDirWithFile() || host.extractOpts.GetChown() == nil || host.extractOpts.GetChown().GetUid() != 1000 || host.extractOpts.GetChown().GetGid() != 1001 {
		t.Fatalf("unexpected ExtractOptions: %+v", host.extractOpts)
	}

	// Early rejection closes read end without deadlocking a large writer and maps INVALID_ARGUMENT.
	host.rejectEarly = true
	host.extractRes = &hostedpb.FileOpResult{
		Status: hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
		Error:  "destination is marked read-only",
	}
	if err := fs.ExtractToDir(context.Background(), "c1", true, nil, nil, false, "/ro", snapshotter.ExtractOptions{}, bytes.NewReader(payload)); !errors.Is(err, errdefs.ErrInvalidArgument) {
		t.Fatalf("ExtractToDir early reject = %v, want ErrInvalidArgument", err)
	}
}

func TestContainerFSReadFileRunningAndOfflineBindMount(t *testing.T) {
	host := &stubArchiveHost{}
	rt := &taskRuntime{
		tasks: map[string]*task{
			"moby:c1": {id: "c1", container: "moby:c1"},
		},
	}

	// Running container reads route through Sentry ReadPath with structured errors.
	fs := &containerFS{runtime: rt, sentry: host}
	host.readResp = &hostedpb.FileContent{
		Result: &hostedpb.FileContent_Data{Data: []byte("alice:x:1001:1001::/home/alice:/bin/sh\n")},
	}
	got, err := fs.ReadFile(context.Background(), "c1", true, nil, nil, "/etc/passwd")
	if err != nil || string(got) != "alice:x:1001:1001::/home/alice:/bin/sh\n" {
		t.Fatalf("ReadFile running = (%q, %v)", got, err)
	}
	if host.readMax != maxReadPathBytes {
		t.Fatalf("ReadPath maxBytes = %d, want %d", host.readMax, maxReadPathBytes)
	}

	host.readResp = &hostedpb.FileContent{
		Result: &hostedpb.FileContent_Error{
			Error: &hostedpb.FileOpResult{
				Status: hostedpb.FileStatus_FILE_STATUS_NOT_FOUND,
				Error:  "no such file or directory",
			},
		},
	}
	if _, err := fs.ReadFile(context.Background(), "c1", true, nil, nil, "/etc/missing"); !errors.Is(err, os.ErrNotExist) || !os.IsNotExist(err) {
		t.Fatalf("ReadFile running missing = %v, want os.ErrNotExist", err)
	}

	host.readResp = &hostedpb.FileContent{
		Result: &hostedpb.FileContent_Error{
			Error: &hostedpb.FileOpResult{
				Status: hostedpb.FileStatus_FILE_STATUS_INVALID_ARGUMENT,
				Error:  "file exceeds limit",
			},
		},
	}
	if _, err := fs.ReadFile(context.Background(), "c1", true, nil, nil, "/etc/big"); !errors.Is(err, errdefs.ErrInvalidArgument) {
		t.Fatalf("ReadFile running oversize = %v, want ErrInvalidArgument", err)
	}

	// Offline container ReadFile honors bind mounts layered over the rootfs.
	dataDir := t.TempDir()
	dfHost, err := decorfs.OpenHost(dataDir)
	if err != nil {
		t.Fatalf("OpenHost: %v", err)
	}
	t.Cleanup(func() { _ = dfHost.Close() })

	rootfsDir := filepath.Join(dataDir, "rootfs")
	if err := os.MkdirAll(filepath.Join(rootfsDir, "etc"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(rootfsDir, "etc", "passwd"), []byte("root:x:0:0::/root:/bin/sh\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	overridePasswd := filepath.Join(dataDir, "host-passwd")
	if err := os.WriteFile(overridePasswd, []byte("bob:x:2000:2000::/home/bob:/bin/sh\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	offlineFS := &containerFS{host: dfHost}
	rootfs := []mount.Mount{{Type: "bind", Source: rootfsDir, Options: []string{"ro", "rbind"}}}
	mounts := []snapshotter.BindMount{{Destination: "/etc/passwd", Source: overridePasswd, ReadOnly: true}}
	offlineData, err := offlineFS.ReadFile(context.Background(), "c1", false, rootfs, mounts, "/etc/passwd")
	if err != nil || string(offlineData) != "bob:x:2000:2000::/home/bob:/bin/sh\n" {
		t.Fatalf("ReadFile offline bind-mounted /etc/passwd = (%q, %v)", offlineData, err)
	}
}
