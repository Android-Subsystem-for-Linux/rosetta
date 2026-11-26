// Package adb runs the adb commands that the Mac programs share: choosing the
// device, starting the Supervisor foreground service, and forwarding ports.
package adb

import (
	"context"
	"fmt"
	"os/exec"
	"strconv"
	"strings"
	"time"
)

// Device is one adb device; an empty Serial lets adb choose the only one.
type Device struct {
	Serial string
}

// Run runs adb on the device and returns its combined output.
func (d *Device) Run(ctx context.Context, arguments ...string) ([]byte, error) {
	call, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	if d.Serial != "" {
		arguments = append([]string{"-s", d.Serial}, arguments...)
	}
	output, err := exec.CommandContext(call, "adb", arguments...).CombinedOutput()
	if err != nil {
		return nil, fmt.Errorf("adb %v: %w: %s", arguments, err, strings.TrimSpace(string(output)))
	}
	return output, nil
}

// Resolve fixes Serial to the device that adb selects.
func (d *Device) Resolve(ctx context.Context) error {
	serial, err := d.Run(ctx, "get-serialno")
	if err != nil {
		return err
	}
	d.Serial = strings.TrimSpace(string(serial))
	if d.Serial == "" || d.Serial == "unknown" || strings.ContainsAny(d.Serial, "\r\n") {
		return fmt.Errorf("adb 未选择唯一在线设备: %q", d.Serial)
	}
	return nil
}

// StartSupervisor starts the app's foreground service; starting a running
// service does nothing.
func (d *Device) StartSupervisor(ctx context.Context) error {
	output, err := d.Run(ctx, "shell", "am", "start-foreground-service", "-n", "com.github.rosetta.app/com.github.rosetta.core.SupervisorService")
	if err != nil {
		return err
	}
	if !strings.HasPrefix(strings.TrimSpace(string(output)), "Starting service: Intent") || strings.Contains(string(output), "Error") || strings.Contains(string(output), "Exception") {
		return fmt.Errorf("supervisor 启动被拒绝: %s", strings.TrimSpace(string(output)))
	}
	return nil
}

// Forward maps a free Mac TCP port to the device socket remote and returns
// the port. The caller removes the mapping with RemoveForward.
func (d *Device) Forward(ctx context.Context, remote string) (int, error) {
	output, err := d.Run(ctx, "forward", "tcp:0", remote)
	if err != nil {
		return 0, err
	}
	port, err := strconv.Atoi(strings.TrimSpace(string(output)))
	if err != nil || port <= 0 || port > 65535 {
		return 0, fmt.Errorf("adb forward 没有返回端口: %q", output)
	}
	return port, nil
}

// RemoveForward removes the mapping of a port that Forward returned.
func (d *Device) RemoveForward(port int) error {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_, err := d.Run(ctx, "forward", "--remove", "tcp:"+strconv.Itoa(port))
	return err
}
