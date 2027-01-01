package devtools

import (
	"path"
	"strings"
	"testing"

	specs "github.com/opencontainers/runtime-spec/specs-go"
)

// Run with a Debian glibc guest rootfs containing pactl, pacat, paplay, aplay,
// the ALSA PulseAudio plugin, and /tone.wav.
func TestGuestPulsePlayback(t *testing.T) {
	f := newAndroidFixture(t)
	const script = `set -eu
test "$PULSE_SERVER" = unix:/mnt/asl/run/pulse/native
test -S /mnt/asl/run/pulse/native
test -r /mnt/asl/opt/audio/alsa/pulse.conf
test -r /mnt/asl/opt/audio/pipewire/pulse-tunnel.conf
test -r /mnt/asl/opt/audio/pipewire/pulse-tunnel-mic.conf
test -r /mnt/asl/opt/audio/wireplumber/disable-libcamera.conf
pactl info
paplay /tone.wav
ALSA_CONFIG_PATH=/mnt/asl/opt/audio/alsa/pulse.conf aplay -q -D default /tone.wav
	dd if=/dev/zero bs=192000 count=5 2>/dev/null | pacat --playback --raw --format=s16le --channels=2 --rate=48000
	echo playback-drained`
	dataDir := strings.TrimSpace(f.adb(t, "shell", "run-as", "com.github.asl.rosetta", "pwd"))
	socketDir := path.Join(dataDir, "run", "audio", "pulse")
	b := f.newBundleForProcess(t, specs.Process{
		Args: []string{"/bin/sh", "-ec", script},
		Cwd:  "/",
		User: specs.User{UID: 1000, GID: 1000},
		Env: []string{
			"HOME=/tmp",
			"LC_ALL=C",
			"PATH=/usr/bin:/bin",
			"PULSE_SERVER=unix:/mnt/asl/run/pulse/native",
		},
	}, func(spec *specs.Spec) {
		spec.Annotations["dev.asl.audio"] = "true"
		spec.Annotations["dev.gvisor.flag.host-uds"] = "open"
		spec.Mounts = append(spec.Mounts, specs.Mount{
			Destination: "/mnt/asl/run/pulse",
			Type:        "bind",
			Source:      socketDir,
			Options:     []string{"bind", "ro"},
		})
		for i := range spec.Mounts {
			if spec.Mounts[i].Destination == "/tmp" {
				spec.Mounts[i].Options = []string{"mode=1777"}
			}
		}
	})
	f.cleanupContainer(t, b.id)
	output, err := b.runCmd(t).CombinedOutput()
	if err != nil || !strings.Contains(string(output), "Default Sink: asl_output") ||
		!strings.Contains(string(output), "playback-drained") {
		t.Fatalf("guest PulseAudio playback: %v\n%s", err, output)
	}
	t.Logf("%s", output)
}
