package main

import (
	"context"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc/v1"
	"google.golang.org/protobuf/proto"
)

func fixtureADB(t *testing.T, replies ...[]byte) string {
	t.Helper()
	directory := t.TempDir()
	log := filepath.Join(directory, "calls")
	for index, reply := range replies {
		name := filepath.Join(directory, "reply-"+strconv.Itoa(index+1))
		if err := os.WriteFile(name, reply, 0600); err != nil {
			t.Fatal(err)
		}
	}
	script := `#!/bin/sh
printf '%s\n' "$*" >> "$ROSETTA_ADB_FIXTURE/calls"
serial=${ANDROID_SERIAL:-fixture-device}
if [ "$1" = '-s' ]; then serial=$2; shift 2; fi
if [ "$serial" = "$ROSETTA_ADB_REJECT_DEVICE" ]; then printf 'device not found: %s\n' "$serial" >&2; exit 1; fi
case "$1 $2" in
 'get-serialno ') printf '%s\n' "$serial" ;;
 'reverse --no-rebind')
  if [ "$ROSETTA_ADB_COLLISION" = 1 ] && [ ! -f "$ROSETTA_ADB_FIXTURE/collision" ]; then
   touch "$ROSETTA_ADB_FIXTURE/collision"; printf 'cannot rebind existing socket\n' >&2; exit 1
  fi ;;
 'reverse --remove') ;;
 'shell am') if [ "$ROSETTA_ADB_AM_ERROR" = 1 ]; then printf 'Error: service not found\n'; else printf 'Starting service: Intent\n'; fi ;;
 'shell -T')
  n=1
  if [ -f "$ROSETTA_ADB_FIXTURE/count" ]; then n=$(($(cat "$ROSETTA_ADB_FIXTURE/count")+1)); fi
  printf '%s' "$n" > "$ROSETTA_ADB_FIXTURE/count"
  cat "$ROSETTA_ADB_FIXTURE/reply-$n" ;;
 *) printf 'unexpected fixture command\n' >&2; exit 1 ;;
esac
`
	if err := os.WriteFile(filepath.Join(directory, "adb"), []byte(script), 0700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("ROSETTA_ADB_FIXTURE", directory)
	t.Setenv("ANDROID_SERIAL", "fixture-device")
	t.Setenv("PATH", directory+string(os.PathListSeparator)+os.Getenv("PATH"))
	return log
}

func attachAccepted(t *testing.T) []byte {
	t.Helper()
	data, err := proto.Marshal(&runscpb.AttachResult{
		Result: &runscpb.AttachResult_Accepted{Accepted: &runscpb.AttachAccepted{}},
	})
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func attachError(t *testing.T, message string) []byte {
	t.Helper()
	data, err := proto.Marshal(&runscpb.AttachResult{
		Result: &runscpb.AttachResult_Error{Error: message},
	})
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func TestConnectedBootstrapUsesOneCallAndOwnsOneReverse(t *testing.T) {
	log := fixtureADB(t, attachAccepted(t))
	bridge := adbBridge{}
	if err := bridge.open(t.Context(), 43210); err != nil {
		t.Fatal(err)
	}
	if err := bridge.attach(t.Context(), "token"); err != nil {
		t.Fatal(err)
	}
	if err := bridge.close(); err != nil {
		t.Fatal(err)
	}
	bytes, err := os.ReadFile(log)
	if err != nil {
		t.Fatal(err)
	}
	calls := string(bytes)
	if strings.Count(calls, "shell -T content read") != 1 || strings.Contains(calls, "shell am") ||
		!strings.Contains(calls, "-s fixture-device reverse --no-rebind tcp:43210 tcp:43210") ||
		!strings.Contains(calls, "-s fixture-device reverse --remove tcp:43210") || strings.Contains(calls, "--remove-all") ||
		!strings.Contains(calls, "--uri 'content://com.github.rosetta.app.runsc/attach?port=43210&token=token'") ||
		strings.Contains(calls, "--extra") || strings.Contains(calls, "--arg") {
		t.Fatalf("unexpected adb ownership: %s", calls)
	}
}

func TestFGSRequestsAreExplicitAndNotPermanentlyCached(t *testing.T) {
	log := fixtureADB(t)
	bridge := adbBridge{serial: "fixture-device", port: 43210}
	for range 2 {
		if err := bridge.startSupervisor(t.Context()); err != nil {
			t.Fatal(err)
		}
	}
	bytes, err := os.ReadFile(log)
	if err != nil {
		t.Fatal(err)
	}
	if calls := string(bytes); strings.Count(calls, "shell am start-foreground-service") != 2 || strings.Contains(calls, "shell content") {
		t.Fatalf("unexpected startup: %s", calls)
	}
}

func TestFGSRejectedWithSuccessfulADBExitIsFailure(t *testing.T) {
	fixtureADB(t)
	t.Setenv("ROSETTA_ADB_AM_ERROR", "1")
	bridge := adbBridge{serial: "fixture-device"}
	if err := bridge.startSupervisor(t.Context()); err == nil {
		t.Fatal("am error accepted")
	}
}

func TestRejectedAndUnknownBootstrapAreNotRetried(t *testing.T) {
	for index, reply := range [][]byte{
		attachError(t, "fixture failure"),
		[]byte("not a protobuf"),
		{0x18, 0x01},
	} {
		t.Run(strconv.Itoa(index), func(t *testing.T) {
			log := fixtureADB(t, reply)
			bridge := adbBridge{serial: "fixture-device", port: 43210}
			if err := bridge.attach(t.Context(), "token"); err == nil {
				t.Fatal("invalid result accepted")
			}
			bytes, err := os.ReadFile(log)
			if err != nil {
				t.Fatal(err)
			}
			if strings.Count(string(bytes), "shell -T content read") != 1 || strings.Contains(string(bytes), "shell am") {
				t.Fatalf("invalid retry: %s", bytes)
			}
		})
	}
}

func TestReverseCollisionRetainsOnlyAcquiredMapping(t *testing.T) {
	log := fixtureADB(t)
	t.Setenv("ROSETTA_ADB_COLLISION", "1")
	bridge := adbBridge{}
	if err := bridge.open(t.Context(), 43210); err != nil {
		t.Fatal(err)
	}
	if err := bridge.close(); err != nil {
		t.Fatal(err)
	}
	bytes, err := os.ReadFile(log)
	if err != nil {
		t.Fatal(err)
	}
	calls := string(bytes)
	if strings.Count(calls, "reverse --no-rebind") != 2 || strings.Count(calls, "reverse --remove") != 1 ||
		!strings.Contains(calls, "reverse --remove tcp:"+strconv.Itoa(bridge.port)) {
		t.Fatalf("bad reverse ownership: %s", calls)
	}
}

func TestMalformedContentCannotBecomeSuccess(t *testing.T) {
	for index, reply := range [][]byte{
		nil,
		[]byte("Error while accessing provider"),
		{0xff},
		{0x18, 0x01},
		attachError(t, ""),
	} {
		t.Run(strconv.Itoa(index), func(t *testing.T) {
			fixtureADB(t, reply)
			bridge := adbBridge{serial: "fixture-device", port: 43210}
			if err := bridge.attach(t.Context(), "token"); err == nil {
				t.Fatalf("invalid content output accepted: %x", reply)
			}
		})
	}
}

func TestAttachErrorPreservesStackTrace(t *testing.T) {
	const text = "java.lang.IllegalArgumentException: bad port\n\tat com.github.rosetta.workers.RunscEdgeProvider.openFile(RunscEdgeProvider.kt:1)"
	log := fixtureADB(t, attachError(t, text))
	bridge := adbBridge{serial: "fixture-device", port: 43210}
	err := bridge.attach(t.Context(), "token")
	if err == nil || err.Error() != "设备接入拒绝: "+text {
		t.Fatalf("rejection = %v", err)
	}
	if calls, readErr := os.ReadFile(log); readErr != nil || strings.Count(string(calls), "shell -T content read") != 1 {
		t.Fatalf("unexpected adb calls: %q, %v", calls, readErr)
	}
}

func TestBootstrapCancellationDoesNotWaitForFullDeadline(t *testing.T) {
	fixtureADB(t, attachAccepted(t))
	bridge := adbBridge{serial: "fixture-device", port: 43210}
	ctx, cancel := context.WithTimeout(t.Context(), time.Nanosecond)
	defer cancel()
	if err := bridge.attach(ctx, "token"); err == nil {
		t.Fatal("cancelled bootstrap succeeded")
	}
}
