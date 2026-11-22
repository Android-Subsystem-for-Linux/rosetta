package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/binary"
	"fmt"
	"net/url"
	"os/exec"
	"strconv"
	"strings"
	"time"

	runscpb "github.com/LukeXeon/rosetta/core/api/rosetta/runsc"
	"google.golang.org/protobuf/proto"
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

func (a *adbBridge) resolve(ctx context.Context) error {
	serial, err := a.execute(ctx, "get-serialno")
	if err != nil {
		return err
	}
	a.serial = strings.TrimSpace(string(serial))
	if a.serial == "" || a.serial == "unknown" || strings.ContainsAny(a.serial, "\r\n") {
		return fmt.Errorf("adb 未选择唯一在线设备: %q", a.serial)
	}
	return nil
}

func (a *adbBridge) open(ctx context.Context, hostPort int) error {
	if err := a.resolve(ctx); err != nil {
		return err
	}
	port := hostPort
	var err error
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
	uri := url.URL{
		Scheme: "content",
		Host:   "com.github.rosetta.app.runsc",
		Path:   "/attach",
		RawQuery: url.Values{
			"port":  []string{strconv.Itoa(a.port)},
			"token": []string{token},
		}.Encode(),
	}
	call, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	arguments := []string{"shell", "-T", "content", "read", "--uri", "'" + uri.String() + "'"}
	if a.serial != "" {
		arguments = append([]string{"-s", a.serial}, arguments...)
	}
	command := exec.CommandContext(call, "adb", arguments...)
	var stdout, stderr bytes.Buffer
	command.Stdout, command.Stderr = &stdout, &stderr
	runErr := command.Run()
	diagnostic := strings.TrimSpace(strings.ReplaceAll(stderr.String(), token, "<redacted>"))
	if stdout.Len() == 0 {
		return fmt.Errorf("设备接入无回执: %v: %s", runErr, diagnostic)
	}
	result := new(runscpb.AttachResult)
	if err := proto.Unmarshal(stdout.Bytes(), result); err != nil {
		return fmt.Errorf("设备接入回执无法解析: %w: %x: %s", err, stdout.Bytes(), diagnostic)
	}
	switch value := result.Result.(type) {
	case *runscpb.AttachResult_Accepted:
		return nil
	case *runscpb.AttachResult_Error:
		if value.Error == "" {
			return fmt.Errorf("设备接入拒绝: 空错误文本")
		}
		return fmt.Errorf("设备接入拒绝: %s", value.Error)
	default:
		return fmt.Errorf("设备接入回执缺少结果")
	}
}

func (a *adbBridge) startSupervisor(ctx context.Context) error {
	output, err := a.execute(ctx, "shell", "am", "start-foreground-service", "-n", "com.github.rosetta.app/com.github.rosetta.core.SupervisorService")
	if err != nil {
		return err
	}
	if !strings.HasPrefix(strings.TrimSpace(string(output)), "Starting service: Intent") || strings.Contains(string(output), "Error") || strings.Contains(string(output), "Exception") {
		return fmt.Errorf("supervisor 启动被拒绝: %s", strings.TrimSpace(string(output)))
	}
	return nil
}

// forward maps a free Mac TCP port to the device socket remote and returns
// the port. The caller removes the mapping with removeForward.
func (a *adbBridge) forward(ctx context.Context, remote string) (int, error) {
	output, err := a.execute(ctx, "forward", "tcp:0", remote)
	if err != nil {
		return 0, err
	}
	port, err := strconv.Atoi(strings.TrimSpace(string(output)))
	if err != nil || port <= 0 || port > 65535 {
		return 0, fmt.Errorf("adb forward 没有返回端口: %q", output)
	}
	return port, nil
}

func (a *adbBridge) removeForward(port int) error {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_, err := a.execute(ctx, "forward", "--remove", "tcp:"+strconv.Itoa(port))
	return err
}

func (a *adbBridge) close() error {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	_, err := a.execute(ctx, "reverse", "--remove", "tcp:"+strconv.Itoa(a.port))
	return err
}
