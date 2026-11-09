package main

import (
	"context"
	"encoding/json"
	"os/exec"
	"reflect"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestAndroidPS(t *testing.T) {
	f := newAndroidFixture(t)
	command := f.command(t, []string{"sh", "-c", `/bin/busybox sleep 120 & printf '%s %s\n' "$$" "$!"; wait`})
	client := startCLI(t, command)
	id := command.Args[len(command.Args)-1]
	pids := f.waitForProcesses(t, id, 2)
	table := f.processOutput(t, "ps", id)
	for _, operation := range []string{"pause", "resume"} {
		f.processOutput(t, operation, id)
		var observed []int
		if err := json.Unmarshal([]byte(f.processOutput(t, "ps", "--format=json", id)), &observed); err != nil || !reflect.DeepEqual(observed, pids) {
			t.Fatalf("%s changed process list: %v %v want %v", operation, observed, err, pids)
		}
	}
	f.processOutput(t, "kill", "--all", id, "KILL")
	client.finished(t)
	exit, ok := client.err.(*exec.ExitError)
	if !ok || exit.ExitCode() != 137 || client.stderr.Len() != 0 {
		t.Fatalf("guest exit: %v stderr=%q", client.err, &client.stderr)
	}
	fields := strings.Fields(client.stdout.String())
	if len(fields) != 2 {
		t.Fatalf("guest PID report: %q", &client.stdout)
	}
	var guestPIDs []int
	for _, field := range fields {
		pid, err := strconv.Atoi(field)
		if err != nil {
			t.Fatal(err)
		}
		guestPIDs = append(guestPIDs, pid)
	}
	if guestPIDs[0] != 1 || !reflect.DeepEqual(pids, guestPIDs) {
		t.Fatalf("ps PIDs=%v guest PIDs=%v", pids, guestPIDs)
	}
	f.checkProcessTable(t, table, guestPIDs)
	f.waitAbsent(t, id)
	missing := exec.CommandContext(t.Context(), f.binary, "--device", f.bridge.serial, "ps", "--format=json", id)
	if output, err := missing.CombinedOutput(); err == nil || !strings.Contains(string(output), id) {
		t.Fatalf("deleted container ps: %v %s", err, output)
	}
}

func (f *androidFixture) processOutput(t *testing.T, args ...string) string {
	t.Helper()
	command := exec.CommandContext(t.Context(), f.binary, append([]string{"--device", f.bridge.serial}, args...)...)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("%v: %v %s", args, err, output)
	}
	return string(output)
}

func (f *androidFixture) waitForProcesses(t *testing.T, id string, count int) []int {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()
	for {
		output, err := exec.CommandContext(ctx, f.binary, "--device", f.bridge.serial, "ps", "--format=json", id).CombinedOutput()
		var pids []int
		if err == nil && json.Unmarshal(output, &pids) == nil && len(pids) == count {
			return pids
		}
		select {
		case <-ctx.Done():
			t.Fatalf("processes did not start: %v %s", err, output)
		case <-time.After(100 * time.Millisecond):
		}
	}
}

func (f *androidFixture) checkProcessTable(t *testing.T, table string, pids []int) {
	t.Helper()
	rows := strings.Split(strings.TrimSpace(table), "\n")
	if len(rows) != len(pids)+1 {
		t.Fatalf("unexpected ps rows: %q", table)
	}
	if strings.Join(strings.Fields(rows[0]), " ") != "UID PID PPID PGID C TTY STIME TIME CMD" {
		t.Fatalf("unexpected ps columns: %q", rows[0])
	}
	for i, line := range rows[1:] {
		fields := strings.Fields(line)
		parent := 0
		if i != 0 {
			parent = pids[0]
		}
		if len(fields) != 9 || fields[0] != "0" || fields[1] != strconv.Itoa(pids[i]) || fields[2] != strconv.Itoa(parent) || fields[3] != strconv.Itoa(pids[0]) || fields[5] != "?" {
			t.Fatalf("unexpected process row: %q", line)
		}
	}
}
