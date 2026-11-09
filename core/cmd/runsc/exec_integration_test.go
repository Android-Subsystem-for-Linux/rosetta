package main

import (
	"os/exec"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestAndroidExecDefaults(t *testing.T) {
	f := newAndroidFixture(t)
	umask := uint32(0o027)
	cases := []struct {
		name    string
		process specs.Process
		argv    []string
		want    string
	}{
		{
			name: "configured_process",
			process: specs.Process{
				Env: []string{"PATH=/container/bin", "HOME=/home/guest", "ROSETTA_EXEC_VALUE=two words 雪"},
				Cwd: "/tmp",
				User: specs.User{
					UID: 1001, GID: 1002, AdditionalGids: []uint32{1003, 1004}, Umask: &umask,
				},
				Capabilities: &specs.LinuxCapabilities{Bounding: []string{"CAP_CHOWN"}},
			},
			argv: []string{"/bin/busybox", "sh", "-c", `
printf '%s\n' "$ROSETTA_EXEC_VALUE" "$PATH" "$HOME"
pwd
/bin/busybox id -u
/bin/busybox id -g
/bin/busybox id -G
umask
while read -r name value rest; do
    case "$name" in CapBnd:) printf '%s\n' "$value";; esac
done < /proc/self/status`},
			want: "two words 雪\n/container/bin\n/home/guest\n/tmp\n1001\n1002\n1002 1003 1004\n0027\n0000000000000001\n",
		},
		{
			name:    "no_path",
			process: specs.Process{Env: []string{"HOME=/chosen"}, Cwd: "/"},
			argv:    []string{"/bin/busybox", "env"},
			want:    "HOME=/chosen\n",
		},
	}
	for _, test := range cases {
		t.Run(test.name, func(t *testing.T) {
			test.process.Args = []string{"/bin/busybox", "sleep", "120"}
			command := f.commandForProcess(t, test.process)
			parent := startCLI(t, command)
			id := command.Args[len(command.Args)-1]
			f.waitForProcesses(t, id, 1)
			args := append([]string{"--device", f.bridge.serial, "exec", id, "--"}, test.argv...)
			child := startCLI(t, exec.CommandContext(t.Context(), f.binary, args...))
			child.finished(t)
			if child.err != nil || child.stdout.String() != test.want || child.stderr.Len() != 0 {
				t.Fatalf("exec: %v stdout=%q stderr=%q want=%q", child.err, &child.stdout, &child.stderr, test.want)
			}
			f.processOutput(t, "kill", "--all", id, "KILL")
			parent.finished(t)
			exit, ok := parent.err.(*exec.ExitError)
			if !ok || exit.ExitCode() != 137 || parent.stdout.Len() != 0 || parent.stderr.Len() != 0 {
				t.Fatalf("init: %v stdout=%q stderr=%q", parent.err, &parent.stdout, &parent.stderr)
			}
			f.waitAbsent(t, id)
		})
	}
}
