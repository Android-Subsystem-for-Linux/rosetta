//go:build linux || android

package boot

import (
	"io"
	"strings"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/kernel/version"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func TestKernelReleasePropagatesToProcfs(t *testing.T) {
	r, ctx, root, _ := stageTestRuntime(
		t,
		"kernel-release",
		nil,
		[]specs.Mount{{Destination: "/proc", Type: "proc"}},
		nil,
	)

	if got := version.LinuxRelease(); got != kernelRelease {
		t.Fatalf("version.LinuxRelease() = %q, want %q", got, kernelRelease)
	}

	readProc := func(path string) string {
		t.Helper()
		file, err := r.Kernel.VFS().OpenAt(ctx, r.RootCreds, &vfs.PathOperation{
			Root:               root,
			Start:              root,
			Path:               fspath.Parse(path),
			FollowFinalSymlink: true,
		}, &vfs.OpenOptions{Flags: linux.O_RDONLY})
		if err != nil {
			t.Fatalf("OpenAt(%s): %v", path, err)
		}
		defer file.DecRef(ctx)
		var out strings.Builder
		buf := make([]byte, 256)
		for {
			n, rerr := file.Read(ctx, usermem.BytesIOSequence(buf), vfs.ReadOptions{})
			if n > 0 {
				out.Write(buf[:n])
			}
			if rerr == io.EOF || (n == 0 && rerr == nil) {
				break
			}
			if rerr != nil {
				t.Fatalf("Read(%s): %v", path, rerr)
			}
		}
		return out.String()
	}

	if got := readProc("/proc/sys/kernel/osrelease"); got != kernelRelease {
		t.Fatalf("/proc/sys/kernel/osrelease = %q, want %q", got, kernelRelease)
	}
	wantVersion := version.LinuxSysname + " version " + kernelRelease + " " + version.LinuxVersion + "\n"
	if got := readProc("/proc/version"); got != wantVersion {
		t.Fatalf("/proc/version = %q, want %q", got, wantVersion)
	}
	wantCmdline := "BOOT_IMAGE=/vmlinuz-" + kernelRelease + " quiet\n"
	if got := readProc("/proc/cmdline"); got != wantCmdline {
		t.Fatalf("/proc/cmdline = %q, want %q", got, wantCmdline)
	}

	invalidReleases := []string{
		"",
		strings.Repeat("a", linux.UTSLen+1),
		"4.19.0\x00asl",
		"4.19.0\nasl",
		"4.19.0\rasl",
	}
	for _, bad := range invalidReleases {
		if err := version.SetRelease(bad); err == nil {
			t.Fatalf("version.SetRelease(%q) succeeded, want error", bad)
		}
	}
	if got := version.LinuxRelease(); got != kernelRelease {
		t.Fatalf("version.LinuxRelease() changed after invalid SetRelease: got %q, want %q", got, kernelRelease)
	}
}
