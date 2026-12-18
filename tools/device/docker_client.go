package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/device/adb"
)

const maxDockerFrameBytes = 16 * 1024 * 1024

// dockerTunnel runs `devtools docker --socket <sock>` and speaks Docker HTTP API over Unix socket.
type dockerTunnel struct {
	sock   string
	cmd    *exec.Cmd
	client *http.Client
}

func startDockerTunnel(cli, serial string) (*dockerTunnel, error) {
	sock := filepath.Join(os.TempDir(), fmt.Sprintf("rgfx-%d.sock", os.Getpid()))
	_ = os.Remove(sock)
	argv := adb.APEArgv(cli, "--device", serial, "docker", "--socket", sock, "--context", "rosetta-graphics")
	cmd := exec.Command(argv[0], argv[1:]...)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Start(); err != nil {
		return nil, fmt.Errorf("start devtools docker tunnel: %w", err)
	}
	dt := &dockerTunnel{
		sock: sock,
		cmd:  cmd,
		client: &http.Client{Transport: &http.Transport{
			DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
				return (&net.Dialer{Timeout: 5 * time.Second}).DialContext(ctx, "unix", sock)
			},
		}},
	}
	for deadline := time.Now().Add(20 * time.Second); time.Now().Before(deadline); time.Sleep(200 * time.Millisecond) {
		if resp, err := dt.client.Get("http://docker/_ping"); err == nil {
			_, _ = io.Copy(io.Discard, resp.Body)
			_ = resp.Body.Close()
			if resp.StatusCode == http.StatusOK {
				return dt, nil
			}
		}
	}
	dt.close()
	return nil, fmt.Errorf("devtools docker tunnel did not become ready at %s: %s", sock, stderr.String())
}

func (dt *dockerTunnel) close() {
	if dt == nil {
		return
	}
	if dt.cmd != nil && dt.cmd.Process != nil {
		_ = dt.cmd.Process.Kill()
		_ = dt.cmd.Wait()
	}
	_ = os.Remove(dt.sock)
}

func (dt *dockerTunnel) doRequest(method, reqPath, contentType string, body io.Reader, size int64, timeout time.Duration) (*http.Response, context.CancelFunc, error) {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	req, err := http.NewRequestWithContext(ctx, method, "http://docker"+reqPath, body)
	if err != nil {
		cancel()
		return nil, nil, err
	}
	if size >= 0 {
		req.ContentLength = size
	}
	if contentType != "" {
		req.Header.Set("Content-Type", contentType)
	}
	resp, err := dt.client.Do(req)
	if err != nil {
		cancel()
		return nil, nil, err
	}
	return resp, cancel, nil
}

func (dt *dockerTunnel) doRead(method, reqPath, contentType string, body io.Reader, size int64, timeout time.Duration) ([]byte, int, error) {
	resp, cancel, err := dt.doRequest(method, reqPath, contentType, body, size, timeout)
	if err != nil {
		return nil, 0, err
	}
	defer cancel()
	defer func() { _ = resp.Body.Close() }()
	data, err := io.ReadAll(resp.Body)
	return data, resp.StatusCode, err
}

func (dt *dockerTunnel) doJSON(method, reqPath string, body any, timeout time.Duration) ([]byte, int, error) {
	var reader io.Reader
	ct := ""
	if body != nil {
		encoded, err := json.Marshal(body)
		if err != nil {
			return nil, 0, err
		}
		reader, ct = bytes.NewReader(encoded), "application/json"
	}
	return dt.doRead(method, reqPath, ct, reader, -1, timeout)
}

func (dt *dockerTunnel) doJSONExpect(op, method, reqPath string, body any, timeout time.Duration, okCodes []int, out any) error {
	data, code, err := dt.doJSON(method, reqPath, body, timeout)
	if err != nil {
		return err
	}
	if !slices.Contains(okCodes, code) {
		return fmt.Errorf("%s status=%d body=%s", op, code, string(data))
	}
	if out != nil {
		if err := json.Unmarshal(data, out); err != nil {
			return fmt.Errorf("%s bad response: %s", op, string(data))
		}
	}
	return nil
}

func (dt *dockerTunnel) doStream(op, method, reqPath string, body any, timeout time.Duration, onStderrLine func(string)) (string, string, error) {
	var reader io.Reader
	ct := ""
	if body != nil {
		encoded, _ := json.Marshal(body)
		reader, ct = bytes.NewReader(encoded), "application/json"
	}
	resp, cancel, err := dt.doRequest(method, reqPath, ct, reader, -1, timeout)
	if err != nil {
		return "", "", err
	}
	defer cancel()
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		msg, _ := io.ReadAll(io.LimitReader(resp.Body, 4096))
		return "", "", fmt.Errorf("%s status=%d body=%s", op, resp.StatusCode, string(msg))
	}
	return demuxDockerStream(resp.Body, onStderrLine)
}

func (dt *dockerTunnel) imageLabel(ref, key string) (string, bool, error) {
	data, code, err := dt.doJSON(http.MethodGet, "/images/"+url.PathEscape(ref)+"/json", nil, 15*time.Second)
	if err != nil || code == http.StatusNotFound {
		return "", false, err
	}
	if code != http.StatusOK {
		return "", false, fmt.Errorf("inspect image %s status=%d body=%s", ref, code, string(data))
	}
	var inspected struct {
		Config struct {
			Labels map[string]string `json:"Labels"`
		} `json:"Config"`
	}
	if err := json.Unmarshal(data, &inspected); err != nil {
		return "", false, err
	}
	val, ok := inspected.Config.Labels[key]
	return val, ok, nil
}

func (dt *dockerTunnel) importImageReader(repo, tag string, r io.Reader, size int64, labels map[string]string, timeout time.Duration) error {
	q := url.Values{"fromSrc": {"-"}, "repo": {repo}, "tag": {tag}}
	for _, k := range sortedMapKeys(labels) {
		q.Add("changes", fmt.Sprintf("LABEL %s=%s", k, labels[k]))
	}
	body, code, err := dt.doRead(http.MethodPost, "/images/create?"+q.Encode(), "application/x-tar", r, size, timeout)
	if err != nil {
		return fmt.Errorf("docker image import: %w", err)
	}
	if code != http.StatusOK || strings.Contains(string(body), `"error"`) {
		return fmt.Errorf("docker image import status=%d body=%s", code, string(body))
	}
	return nil
}

func (dt *dockerTunnel) importImage(repo, tag string, tarBytes []byte) error {
	return dt.importImageReader(repo, tag, bytes.NewReader(tarBytes), int64(len(tarBytes)), nil, 2*time.Minute)
}

func (dt *dockerTunnel) importImageFile(repo, tag, tarPath string, labels map[string]string, timeout time.Duration) error {
	f, err := os.Open(tarPath)
	if err != nil {
		return fmt.Errorf("open image tar %s: %w", tarPath, err)
	}
	defer func() { _ = f.Close() }()
	fi, err := f.Stat()
	if err != nil {
		return err
	}
	return dt.importImageReader(repo, tag, f, fi.Size(), labels, timeout)
}

func (dt *dockerTunnel) putArchive(cid, dstDir string, tarBytes []byte) error {
	body, code, err := dt.doRead(http.MethodPut, fmt.Sprintf("/containers/%s/archive?path=%s", cid, dstDir),
		"application/x-tar", bytes.NewReader(tarBytes), int64(len(tarBytes)), 30*time.Second)
	if err != nil {
		return err
	}
	if code != http.StatusOK {
		return fmt.Errorf("put archive status=%d body=%s", code, string(body))
	}
	return nil
}

func (dt *dockerTunnel) createContainer(image string, cmd []string, labels map[string]string, env []string) (string, error) {
	return dt.createContainerWithConfig(map[string]any{
		"Image": image, "Cmd": cmd, "Env": env, "Labels": labels, "Tty": false,
	})
}

func (dt *dockerTunnel) createContainerWithConfig(body map[string]any) (string, error) {
	var res struct {
		ID string `json:"Id"`
	}
	err := dt.doJSONExpect("create container", http.MethodPost, "/containers/create", body,
		30*time.Second, []int{http.StatusCreated}, &res)
	if err != nil {
		return "", err
	}
	if res.ID == "" {
		return "", fmt.Errorf("create container returned empty Id")
	}
	return res.ID, nil
}

func (dt *dockerTunnel) containerIP(cid string) (string, error) {
	var inspected struct {
		NetworkSettings struct {
			Networks map[string]struct {
				IPAddress string `json:"IPAddress"`
			} `json:"Networks"`
		} `json:"NetworkSettings"`
	}
	if err := dt.doJSONExpect("inspect container", http.MethodGet, "/containers/"+cid+"/json", nil,
		15*time.Second, []int{http.StatusOK}, &inspected); err != nil {
		return "", err
	}
	for _, name := range sortedMapKeys(inspected.NetworkSettings.Networks) {
		if ip := strings.TrimSpace(inspected.NetworkSettings.Networks[name].IPAddress); ip != "" {
			return ip, nil
		}
	}
	return "", fmt.Errorf("container %s has no IP address assigned", cid)
}

func (dt *dockerTunnel) execContainerDetached(cid string, cmd []string) error {
	var created struct {
		ID string `json:"Id"`
	}
	if err := dt.doJSONExpect("exec create", http.MethodPost, "/containers/"+cid+"/exec", map[string]any{
		"AttachStdout": false, "AttachStderr": false, "Tty": false, "Cmd": cmd,
	}, 15*time.Second, []int{http.StatusCreated}, &created); err != nil {
		return err
	}
	if created.ID == "" {
		return fmt.Errorf("exec create returned empty Id")
	}
	return dt.doJSONExpect("exec start detached", http.MethodPost, "/exec/"+created.ID+"/start",
		map[string]any{"Detach": true, "Tty": false}, 15*time.Second, []int{http.StatusOK}, nil)
}

func (dt *dockerTunnel) startContainer(cid string) error {
	return dt.doJSONExpect("start container", http.MethodPost, "/containers/"+cid+"/start", nil,
		30*time.Second, []int{http.StatusNoContent, http.StatusNotModified}, nil)
}

func (dt *dockerTunnel) removeContainer(cid string) {
	_, _, _ = dt.doJSON(http.MethodDelete, "/containers/"+cid+"?force=1", nil, 15*time.Second)
}

// runContainer creates, starts, waits for, fetches logs from, and removes a single-shot container.
func (dt *dockerTunnel) runContainer(image string, cmd []string, labels map[string]string, env []string, timeout time.Duration) (stdout, stderr string, exitCode int, err error) {
	id, err := dt.createContainer(image, cmd, labels, env)
	if err != nil {
		return "", "", -1, err
	}
	defer dt.removeContainer(id)
	if err := dt.startContainer(id); err != nil {
		return "", "", -1, err
	}
	var waited struct {
		StatusCode int `json:"StatusCode"`
	}
	waitErr := dt.doJSONExpect("wait container", http.MethodPost, "/containers/"+id+"/wait", nil, timeout, []int{http.StatusOK}, &waited)
	stdout, stderr, logErr := dt.doStream("container logs", http.MethodGet, "/containers/"+id+"/logs?stdout=1&stderr=1", nil, 30*time.Second, nil)
	if logErr != nil {
		return stdout, stderr, waited.StatusCode, logErr
	}
	return stdout, stderr, waited.StatusCode, waitErr
}

func (dt *dockerTunnel) execContainer(cid string, cmd []string, timeout time.Duration) (string, string, error) {
	return dt.execContainerStream(cid, cmd, timeout, nil)
}

func (dt *dockerTunnel) execContainerStream(cid string, cmd []string, timeout time.Duration, onStderrLine func(string)) (string, string, error) {
	var created struct {
		ID string `json:"Id"`
	}
	if err := dt.doJSONExpect("exec create", http.MethodPost, "/containers/"+cid+"/exec", map[string]any{
		"AttachStdout": true, "AttachStderr": true, "Tty": false, "Cmd": cmd,
	}, 15*time.Second, []int{http.StatusCreated}, &created); err != nil {
		return "", "", err
	}
	if created.ID == "" {
		return "", "", fmt.Errorf("exec create returned empty Id")
	}
	stdout, stderr, err := dt.doStream("exec start", http.MethodPost, "/exec/"+created.ID+"/start",
		map[string]any{"Detach": false, "Tty": false}, timeout, onStderrLine)
	if err != nil {
		return stdout, stderr, err
	}
	var st struct {
		ExitCode int `json:"ExitCode"`
	}
	if dt.doJSONExpect("exec inspect", http.MethodGet, "/exec/"+created.ID+"/json", nil, 15*time.Second, []int{http.StatusOK}, &st) == nil && st.ExitCode != 0 {
		return stdout, stderr, fmt.Errorf("exec exited with code %d", st.ExitCode)
	}
	return stdout, stderr, nil
}

// demuxDockerStream parses Docker's 8-byte multiplexed stdout/stderr frame headers.
func demuxDockerStream(r io.Reader, onStderrLine func(string)) (string, string, error) {
	var stdout, stderr bytes.Buffer
	var stderrPending strings.Builder
	br, hdr := bufio.NewReader(r), make([]byte, 8)
	for {
		if _, err := io.ReadFull(br, hdr); err != nil {
			if err == io.EOF || err == io.ErrUnexpectedEOF {
				break
			}
			return stdout.String(), stderr.String(), err
		}
		if (hdr[0] != 1 && hdr[0] != 2) || hdr[1] != 0 || hdr[2] != 0 || hdr[3] != 0 {
			return stdout.String(), stderr.String(), fmt.Errorf("corrupt docker stream frame header: %x", hdr)
		}
		size := binary.BigEndian.Uint32(hdr[4:8])
		if size > maxDockerFrameBytes {
			return stdout.String(), stderr.String(), fmt.Errorf("docker stream frame size %d exceeds limit %d", size, maxDockerFrameBytes)
		}
		payload := make([]byte, size)
		if _, err := io.ReadFull(br, payload); err != nil {
			return stdout.String(), stderr.String(), err
		}
		if hdr[0] == 1 {
			stdout.Write(payload)
			continue
		}
		stderr.Write(payload)
		if onStderrLine != nil {
			stderrPending.Write(payload)
			if text := stderrPending.String(); strings.ContainsRune(text, '\n') {
				idx := strings.LastIndexByte(text, '\n')
				for _, line := range strings.Split(text[:idx], "\n") {
					onStderrLine(line)
				}
				stderrPending.Reset()
				stderrPending.WriteString(text[idx+1:])
			}
		}
	}
	if onStderrLine != nil && stderrPending.Len() > 0 {
		onStderrLine(stderrPending.String())
	}
	return stdout.String(), stderr.String(), nil
}
