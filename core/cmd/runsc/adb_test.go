package main

import (
	"context"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

func fixtureADB(t *testing.T, replies ...string) string {
	t.Helper()
	directory := t.TempDir()
	log := filepath.Join(directory, "calls")
	if err := os.WriteFile(filepath.Join(directory, "replies"), []byte(strings.Join(replies, "\n")+"\n"), 0600); err != nil {
		t.Fatal(err)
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
 'shell content')
  n=1
  if [ -f "$ROSETTA_ADB_FIXTURE/count" ]; then n=$(($(cat "$ROSETTA_ADB_FIXTURE/count")+1)); fi
  printf '%s' "$n" > "$ROSETTA_ADB_FIXTURE/count"
  sed -n "${n}p" "$ROSETTA_ADB_FIXTURE/replies" ;;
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

func TestConnectedBootstrapUsesOneCallAndOwnsOneReverse(t *testing.T) {
	log := fixtureADB(t, "Result: Bundle[{accepted=true}]")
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
	if strings.Count(calls, "shell content") != 1 || strings.Contains(calls, "shell am") ||
		!strings.Contains(calls, "-s fixture-device reverse --no-rebind tcp:43210 tcp:43210") ||
		!strings.Contains(calls, "-s fixture-device reverse --remove tcp:43210") || strings.Contains(calls, "--remove-all") ||
		!strings.Contains(calls, "--extra port:l:43210 --extra token:s:token") || strings.Contains(calls, "--arg") {
		t.Fatalf("unexpected adb ownership: %s", calls)
	}
}

func TestFGSRequestsAreExplicitAndNotPermanentlyCached(t *testing.T) {
	log := fixtureADB(t, "Result: Bundle[{accepted=true}]")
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
	for index, reply := range []string{
		"Result: Bundle[{accepted=false, error=fixture failure}]",
		"Result: Bundle[{error=fixture failure, accepted=false}]",
		"Result: Bundle[{accepted=99}]",
		"Result: Bundle[{unknown=true}]",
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
			if strings.Count(string(bytes), "shell content") != 1 || strings.Contains(string(bytes), "shell am") {
				t.Fatalf("invalid retry: %s", bytes)
			}
		})
	}
}

func TestReverseCollisionRetainsOnlyAcquiredMapping(t *testing.T) {
	log := fixtureADB(t, "Result: Bundle[{accepted=true}]")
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
	bridge := adbBridge{}
	for _, reply := range []string{
		"", "Error while accessing provider", "Result: Bundle[{accepted=true, error=conflict}]",
		"Result: Bundle[{accepted=TRUE}]", "Result: Bundle[{accepted=false}]", "Result: Bundle[{accepted=false, error=}]",
		"Result: Bundle[{accepted=true} ]", "Result: Bundle[{accepted=true}]\nResult: Bundle[{accepted=true}]",
		"Result: Bundle[{accepted=false, error=injected accepted=true}]",
	} {
		if err := bridge.checkReply([]byte(reply)); err == nil {
			t.Fatalf("accepted invalid content output %q", reply)
		}
	}
}

func TestBundleRejectionPreservesMessageAndKeyOrder(t *testing.T) {
	bridge := adbBridge{}
	for _, reply := range []string{
		"Result: Bundle[{accepted=false, error=bad port}]",
		"Result: Bundle[{error=bad port, accepted=false}]",
	} {
		if err := bridge.checkReply([]byte(reply)); err == nil || err.Error() != "设备接入拒绝: bad port" {
			t.Fatalf("rejection = %v", err)
		}
	}
}

func TestBootstrapCancellationDoesNotWaitForFullDeadline(t *testing.T) {
	fixtureADB(t, "Result: Bundle[{accepted=true}]")
	bridge := adbBridge{serial: "fixture-device", port: 43210}
	ctx, cancel := context.WithTimeout(t.Context(), time.Nanosecond)
	defer cancel()
	if err := bridge.attach(ctx, "token"); err == nil {
		t.Fatal("cancelled bootstrap succeeded")
	}
}
