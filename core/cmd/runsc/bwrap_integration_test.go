package main

import "testing"

func TestAndroidBwrap(t *testing.T) {
	f := newAndroidFixture(t)
	output := f.controlOutput(t, "bwrap",
		"--ro-bind", f.root, "/", "--ro-bind", f.root+"/bin", "/tools",
		"--tmpfs", "/work", "--proc", "/proc", "--chdir", "/work",
		"--setenv", "MARKER", "obsolete", "--clearenv", "--setenv", "MARKER", "two words",
		"--setenv", "DROP", "yes", "--unsetenv", "DROP",
		"--", "/tools/busybox", "sh", "-ec",
		`test -d /proc/self
printf '%s\n' "$PWD" "$MARKER" "${DROP-unset}" "$1" > result
/bin/busybox cat result`, "--", "--help")
	if want := "/work\ntwo words\nunset\n--help\n"; output != want {
		t.Fatalf("bwrap: got %q, want %q", output, want)
	}
}
