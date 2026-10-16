package main

import (
	"context"
	"crypto/rand"
	"encoding/binary"
	"fmt"
	"os/exec"
	"strconv"
	"strings"
	"time"
)

// adbBridge owns one device selection and only the reverse mapping it created.
type adbBridge struct {
	serial string
	port   int
}

func (a *adbBridge) execute(ctx context.Context, arguments ...string) ([]byte, error) {
	call, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	if a.serial != "" {
		arguments = append([]string{"-s", a.serial}, arguments...)
	}
	output, err := exec.CommandContext(call, "adb", arguments...).CombinedOutput()
	if err != nil {
		return nil, fmt.Errorf("adb %v: %w: %s", arguments, err, strings.TrimSpace(string(output)))
	}
	return output, nil
}

func (a *adbBridge) open(ctx context.Context, hostPort int) error {
	serial, err := a.execute(ctx, "get-serialno")
	if err != nil {
		return err
	}
	a.serial = strings.TrimSpace(string(serial))
	if a.serial == "" || a.serial == "unknown" || strings.ContainsAny(a.serial, "\r\n") {
		return fmt.Errorf("adb 未选择唯一在线设备: %q", a.serial)
	}
	port := hostPort
	for attempt := 0; attempt < 3; attempt++ {
		_, err = a.execute(ctx, "reverse", "--no-rebind", "tcp:"+strconv.Itoa(port), "tcp:"+strconv.Itoa(hostPort))
		if err == nil {
			a.port = port
			return nil
		}
		// Only listener collisions permit choosing another port; offline/permission errors fail.
		if !strings.Contains(err.Error(), "cannot rebind") && !strings.Contains(err.Error(), "cannot bind listener") {
			return err
		}
		var random [2]byte
		if _, randomErr := rand.Read(random[:]); randomErr != nil {
			return randomErr
		}
		port = 1024 + int(binary.LittleEndian.Uint16(random[:]))%(65536-1024)
	}
	return err
}

func (a *adbBridge) attach(ctx context.Context, token string) error {
	output, err := a.execute(ctx, "shell", "content", "call", "--uri", "content://com.github.rosetta.app.runsc", "--method", "attach",
		"--extra", "port:l:"+strconv.Itoa(a.port), "--extra", "token:s:"+token)
	if err != nil {
		return err
	}
	return a.checkReply(output)
}

func (a *adbBridge) startSupervisor(ctx context.Context) error {
	output, err := a.execute(ctx, "shell", "am", "start-foreground-service", "-n", "com.github.rosetta.app/com.github.rosetta.workers.SupervisorService")
	if err != nil {
		return err
	}
	if !strings.HasPrefix(strings.TrimSpace(string(output)), "Starting service: Intent") || strings.Contains(string(output), "Error") || strings.Contains(string(output), "Exception") {
		return fmt.Errorf("supervisor 启动被拒绝: %s", strings.TrimSpace(string(output)))
	}
	return nil
}

func (a *adbBridge) checkReply(output []byte) error {
	const prefix = "Result: Bundle[{"
	text := strings.TrimSpace(string(output))
	position := strings.Index(text, prefix)
	if position < 0 || (position > 0 && text[position-1] != '\n') {
		return fmt.Errorf("无法解析 content 回执: %s", output)
	}
	body, valid := strings.CutSuffix(text[position+len(prefix):], "}]")
	if !valid || strings.Contains(body, prefix) {
		return fmt.Errorf("非法 content 回执: %s", output)
	}
	if body == "accepted=true" {
		return nil
	}
	message, rejected := strings.CutPrefix(body, "accepted=false, error=")
	if !rejected {
		message, rejected = strings.CutSuffix(body, ", accepted=false")
		message, valid = strings.CutPrefix(message, "error=")
		rejected = rejected && valid
	}
	if !rejected || message == "" {
		return fmt.Errorf("非法 content 回执: %s", output)
	}
	return fmt.Errorf("设备接入拒绝: %s", message)
}

func (a *adbBridge) close() error {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_, err := a.execute(ctx, "reverse", "--remove", "tcp:"+strconv.Itoa(a.port))
	return err
}
