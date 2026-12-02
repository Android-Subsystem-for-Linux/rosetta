package devtools

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path"
	"path/filepath"
	"strings"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

// Run with a Debian glibc guest rootfs containing pactl, pacat, paplay, aplay,
// the ALSA PulseAudio plugin, and /tone.wav.
func TestGuestPulsePlayback(t *testing.T) {
	f := newAndroidFixture(t)
	const script = `set -eu
test "$PULSE_SERVER" = unix:/mnt/asl/audio/pulse/native
test -S /mnt/asl/audio/pulse/native
test -r /mnt/asl/audio/alsa/pulse.conf
test -r /mnt/asl/audio/pipewire/pulse-tunnel.conf
pactl info
paplay /tone.wav
ALSA_CONFIG_PATH=/mnt/asl/audio/alsa/pulse.conf aplay -q -D default /tone.wav
dd if=/dev/zero bs=192000 count=5 2>/dev/null | pacat --playback --raw --format=s16le --channels=2 --rate=48000
echo playback-drained`
	cmd := f.commandForProcess(t, specs.Process{
		Args: []string{"/bin/sh", "-ec", script},
		Cwd:  "/",
		User: specs.User{UID: 1000, GID: 1000},
		Env: []string{
			"HOME=/tmp",
			"LC_ALL=C",
			"PATH=/usr/bin:/bin",
			"PULSE_SERVER=unix:/mnt/asl/audio/pulse/native",
		},
	})
	id := cmd.Args[len(cmd.Args)-1]
	f.cleanupContainer(t, id)
	dataDir := strings.TrimSpace(f.adb(t, "shell", "run-as", "com.github.rosetta.app", "pwd"))
	digest := sha256.Sum256([]byte(id))
	socketDir := path.Join(dataDir, "files", "audio", hex.EncodeToString(digest[:12]))

	name := filepath.Join(cmd.Args[len(cmd.Args)-2], "config.json")
	data, err := os.ReadFile(name)
	if err != nil {
		t.Fatal(err)
	}
	var spec specs.Spec
	if err := json.Unmarshal(data, &spec); err != nil {
		t.Fatal(err)
	}
	spec.Annotations["dev.gvisor.flag.host-uds"] = "open"
	spec.Mounts = append(spec.Mounts, specs.Mount{
		Destination: "/mnt/asl/audio/pulse",
		Type:        "bind",
		Source:      socketDir,
		Options:     []string{"bind", "ro"},
	})
	for i := range spec.Mounts {
		if spec.Mounts[i].Destination == "/tmp" {
			spec.Mounts[i].Options = []string{"mode=1777"}
		}
	}
	data, err = json.Marshal(&spec)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(name, data, 0o600); err != nil {
		t.Fatal(err)
	}
	output, err := cmd.CombinedOutput()
	if err != nil || !strings.Contains(string(output), "Default Sink: android_output") ||
		!strings.Contains(string(output), "playback-drained") {
		t.Fatalf("guest PulseAudio playback: %v\n%s", err, output)
	}
	t.Logf("%s", output)
}
