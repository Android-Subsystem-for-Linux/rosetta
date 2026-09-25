// Package anchorfile 用 app 私有目录中的 flock 和原子文件发布现任编排者。
package anchorfile

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sync"
	"time"

	"golang.org/x/sys/unix"
)

var (
	ErrHeld     = errors.New("anchorfile: 编排者锁已被持有")
	ErrNoLeader = errors.New("anchorfile: 没有存活的编排者")
)

type Content struct {
	Endpoint  string `json:"endpoint"`
	Term      uint64 `json:"term"`
	PID       int    `json:"pid"`
	WrittenAt int64  `json:"written_at"`
}

func paths(dataDir string) (root, anchor, lock string) {
	root = filepath.Join(dataDir, "rosetta")
	return root, filepath.Join(root, "anchor.json"), filepath.Join(root, "orchestrator.lock")
}

// Publisher 在整个编排任期持有锁；取得锁后先让 cluster.BeginTerm 增任期。
type Publisher struct {
	mu      sync.Mutex
	file    *os.File
	dataDir string
}

func Acquire(dataDir string) (*Publisher, error) {
	if dataDir == "" {
		return nil, fmt.Errorf("anchorfile: 缺少 app 私有目录")
	}
	root, _, lock := paths(dataDir)
	if err := os.MkdirAll(root, 0o700); err != nil {
		return nil, err
	}
	file, err := os.OpenFile(lock, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	if err := unix.Flock(int(file.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		_ = file.Close()
		if errors.Is(err, unix.EWOULDBLOCK) || errors.Is(err, unix.EAGAIN) {
			return nil, ErrHeld
		}
		return nil, err
	}
	return &Publisher{file: file, dataDir: dataDir}, nil
}

func (p *Publisher) Publish(endpoint string, term uint64) error {
	if p == nil {
		return fmt.Errorf("anchorfile: 发布者为空")
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.file == nil || endpoint == "" || term == 0 {
		return fmt.Errorf("anchorfile: 发布参数非法")
	}
	root, anchor, _ := paths(p.dataDir)
	file, err := os.CreateTemp(root, "anchor-*.tmp")
	if err != nil {
		return err
	}
	name := file.Name()
	defer os.Remove(name)
	if err := file.Chmod(0o600); err != nil {
		file.Close()
		return err
	}
	content := Content{Endpoint: endpoint, Term: term, PID: os.Getpid(), WrittenAt: time.Now().UnixMilli()}
	if err := json.NewEncoder(file).Encode(content); err != nil {
		file.Close()
		return err
	}
	if err := file.Sync(); err != nil {
		file.Close()
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	if err := os.Rename(name, anchor); err != nil {
		return err
	}
	directory, err := os.Open(root)
	if err != nil {
		return err
	}
	defer directory.Close()
	return directory.Sync()
}

func (p *Publisher) Close() error {
	if p == nil {
		return nil
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.file == nil {
		return nil
	}
	_ = unix.Flock(int(p.file.Fd()), unix.LOCK_UN)
	err := p.file.Close()
	p.file = nil
	return err
}

func LockAlive(dataDir string) (bool, error) {
	_, _, lock := paths(dataDir)
	file, err := os.Open(lock)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	defer file.Close()
	if err := unix.Flock(int(file.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		if errors.Is(err, unix.EWOULDBLOCK) || errors.Is(err, unix.EAGAIN) {
			return true, nil
		}
		return false, err
	}
	_ = unix.Flock(int(file.Fd()), unix.LOCK_UN)
	return false, nil
}

func Read(dataDir string) (*Content, error) {
	_, anchor, _ := paths(dataDir)
	for attempt := 0; attempt < 3; attempt++ {
		data, err := os.ReadFile(anchor)
		if errors.Is(err, os.ErrNotExist) {
			return nil, ErrNoLeader
		}
		if err != nil {
			return nil, err
		}
		var content Content
		if err := json.Unmarshal(data, &content); err != nil {
			return nil, err
		}
		if content.Endpoint == "" || content.Term == 0 {
			return nil, fmt.Errorf("anchorfile: 锚内容非法")
		}
		alive, err := LockAlive(dataDir)
		if err != nil {
			return nil, err
		}
		if !alive {
			return nil, ErrNoLeader
		}
		again, err := os.ReadFile(anchor)
		if err != nil {
			return nil, err
		}
		if string(again) == string(data) {
			return &content, nil
		}
	}
	return nil, fmt.Errorf("anchorfile: 锚正在更替")
}
