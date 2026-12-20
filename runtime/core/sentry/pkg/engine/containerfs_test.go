package engine

import (
	"bytes"
	"context"
	"errors"
	"io"
	"os"
	"testing"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"github.com/containerd/errdefs"
	"github.com/moby/moby/v2/daemon/snapshotter"
	"google.golang.org/protobuf/proto"
)

type stubArchiveHost struct {
	Host
	statResp    *hostedpb.PathStat
	archiveData []byte
	archiveRes  *hostedpb.FileOpResult
	extractRes  *hostedpb.FileOpResult
	extracted   []byte
	extractOpts *hostedpb.ExtractOptions
	rejectEarly bool
}

func (h *stubArchiveHost) StatPathAsync(_, _ string, cb goasync.BytesCompletion) goasync.CancelHandle {
	return goasync.RunBytes(cb, func(context.Context) ([]byte, error) {
		return proto.Marshal(h.statResp)
	})
}

func (h *stubArchiveHost) ArchivePathAsync(_, _ string, outputFD int64, cb goasync.BytesCompletion) goasync.CancelHandle {
	return goasync.RunBytes(cb, func(context.Context) ([]byte, error) {
		f := os.NewFile(uintptr(outputFD), "stub-out")
		if len(h.archiveData) > 0 {
			_, _ = f.Write(h.archiveData)
		}
		_ = f.Close()
		return proto.Marshal(h.archiveRes)
	})
}

func (h *stubArchiveHost) ExtractToDirAsync(_, _ string, options []byte, inputFD int64, cb goasync.BytesCompletion) goasync.CancelHandle {
	return goasync.RunBytes(cb, func(context.Context) ([]byte, error) {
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
	})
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
	if _, err := fs.StatPath(context.Background(), "c1", true, nil, nil, "/missing"); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("StatPath missing = %v, want os.ErrNotExist", err)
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
