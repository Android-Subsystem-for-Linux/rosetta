package devtools

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestAndroidSandboxExec(t *testing.T) {
	f := newAndroidFixture(t)
	t.Setenv("ROSETTA_FORWARD", "from Mac")
	options := filepath.Join(t.TempDir(), "sandbox.textproto")
	text := fmt.Sprintf(`
mounts { target: "/tools" host_mount { host_path: %q } }
mounts { target: "/scratch" sandbox_tmpfs_mount {} }
env_vars { name: "ROSETTA_FORWARD" policy: ENV_VAR_POLICY_FORWARD }
env_vars { name: "ROSETTA_VALUE" value: "one=two" }
env_vars { name: "ROSETTA_VALUE" policy: ENV_VAR_POLICY_UNSET }
`, f.root+"/bin")
	if err := os.WriteFile(options, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
	id := strings.TrimSpace(f.controlOutput(t, "sandboxexec", "--rootfs", f.root,
		"--options", options, "--cwd", "/scratch", "--", "/bin/busybox", "sh", "-c",
		`/tools/busybox printf '%s\n' "$ROSETTA_FORWARD" "${ROSETTA_VALUE-unset}" > result
exec /bin/busybox sleep 120`))
	f.cleanupContainer(t, id)
	output := f.controlOutput(t, "exec", id, "/bin/busybox", "sh", "-c",
		`while [ ! -s result ]; do /bin/busybox sleep 0.05; done; /bin/busybox cat result`)
	if output != "from Mac\nunset\n" {
		t.Fatalf("sandbox program: got %q", output)
	}
	f.controlOutput(t, "kill", id, "KILL")
	f.startWait(t, id, false).result(t, id, 137)
}
