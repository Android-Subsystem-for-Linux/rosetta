package supervisor

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"golang.org/x/sys/unix"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"
)

func newWorkerID() (string, error) {
	var b [8]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return "w" + hex.EncodeToString(b[:]), nil
}

// ProtocolVersion 供 runsc 桥握手校验。
const ProtocolVersion = 1

// SpawnTicket 描述进程职责,不包含宿主组件或槽位。绑定对象留在宿主层。
type SpawnTicket struct {
	WorkerID      string
	Role          string
	ContainerID   string
	RequestID     string
	NativeThreads int64
	SpecJSON      string
}

type cacheFile struct {
	size     int64
	accessed time.Time
}

type Supervisor struct {
	store *store

	mu           sync.Mutex
	containers   map[string]*Container
	cacheRoot    string
	cacheMu      sync.Mutex
	cacheUploads chan struct{}
	cacheJobs    sync.WaitGroup
	cacheClosing bool
	cacheStop    chan struct{}
	cacheBudget  int64
	cacheReaders map[string]map[string]struct{}
	cacheFiles   map[string]cacheFile
	cacheUsed    int64
}

func New(dataDir string) (*Supervisor, error) {
	st, err := openStore(dataDir)
	if err != nil {
		return nil, err
	}
	root := filepath.Join(dataDir, "cache", "a64dbt-v2")
	if err := os.MkdirAll(root, 0700); err != nil {
		st.Close()
		return nil, err
	}
	// 未完成的上传没有发布价值,重启不恢复半条记录。
	_ = filepath.WalkDir(root, func(path string, entry os.DirEntry, err error) error {
		if err == nil && !entry.IsDir() && strings.HasSuffix(entry.Name(), ".tmp") {
			_ = os.Remove(path)
		}
		return nil
	})
	sup := &Supervisor{store: st, containers: make(map[string]*Container), cacheRoot: root,
		cacheUploads: make(chan struct{}, 8), cacheStop: make(chan struct{}),
		cacheBudget: 256 << 20, cacheReaders: make(map[string]map[string]struct{}), cacheFiles: make(map[string]cacheFile)}
	// Supervisor 更替后保守恢复可能仍由 Sandbox 持有的读 FD。
	_ = filepath.WalkDir(root, func(path string, e os.DirEntry, err error) error {
		if err != nil || e.IsDir() || e.Name() != ".readers" {
			return nil
		}
		data, err := os.ReadFile(path)
		if err != nil {
			sup.cacheReaders[filepath.Dir(path)] = map[string]struct{}{"unknown": {}}
			return nil
		}
		var ids []string
		if json.Unmarshal(data, &ids) != nil {
			sup.cacheReaders[filepath.Dir(path)] = map[string]struct{}{"unknown": {}}
			return nil
		}
		readers := make(map[string]struct{})
		for _, id := range ids {
			readers[id] = struct{}{}
		}
		if len(readers) > 0 {
			sup.cacheReaders[filepath.Dir(path)] = readers
		}
		return nil
	})
	_ = filepath.WalkDir(root, func(path string, e os.DirEntry, err error) error {
		if err != nil || e.IsDir() || !strings.HasSuffix(e.Name(), ".a64") {
			return nil
		}
		if info, err := e.Info(); err == nil {
			size := ((info.Size() + 4095) / 4096) * 4096
			sup.cacheFiles[path] = cacheFile{size, info.ModTime()}
			sup.cacheUsed += size
		}
		return nil
	})

	return sup, nil
}

func (s *Supervisor) Close() error {
	s.cacheMu.Lock()
	if !s.cacheClosing {
		s.cacheClosing = true
		close(s.cacheStop)
	}
	s.cacheMu.Unlock()
	s.cacheJobs.Wait()
	return s.store.Close()
}

func (s *Supervisor) Version() int64 { return ProtocolVersion }

// ticketForWorkerID 登记业务身份;宿主随后选择组件。
func (s *Supervisor) ticketForWorkerID(workerID, role, containerID, specJSON string, nativeThreads int, parentID string) (*SpawnTicket, error) {
	w := &Worker{ID: workerID, Role: role, ContainerID: containerID, ParentID: parentID,
		State: WorkerStarting, RequestID: workerID, NativeThreads: nativeThreads}
	if err := s.store.createWorker(context.Background(), w); err != nil {
		return nil, err
	}
	return &SpawnTicket{WorkerID: workerID, Role: role, ContainerID: containerID, RequestID: workerID, NativeThreads: int64(nativeThreads), SpecJSON: specJSON}, nil
}

// RecoverList 输出需要认养的 worker 台账(JSON),供 Kotlin 逐个
// 重绑并 attach;含 sentry 认养必需的 specJson(join containers)。
func (s *Supervisor) RecoverList() (string, error) {
	ctx := context.Background()
	workers, err := s.store.workers(ctx)
	if err != nil {
		return "", err
	}
	type entry struct {
		WorkerID      string `json:"workerId"`
		HostBinding   string `json:"hostBinding"`
		Role          string `json:"role"`
		ContainerID   string `json:"containerId"`
		RequestID     string `json:"requestId"`
		NativeThreads int    `json:"nativeThreads"`
		SpecJSON      string `json:"specJson,omitempty"`
		UID           int    `json:"uid"`
		PID           int    `json:"pid"`
		InstanceID    string `json:"instanceId"`
		Kind          string `json:"processKind"`
	}
	var out []entry
	for _, w := range workers {
		if w.State == WorkerDead {
			continue
		}
		e := entry{w.ID, w.HostBinding, w.Role, w.ContainerID, w.RequestID, w.NativeThreads, "", w.UID, w.PID, w.InstanceID, w.Kind}
		if w.Role == RoleSentry && w.ContainerID != "" {
			if c, err := s.store.container(ctx, w.ContainerID); err == nil && c != nil {
				e.SpecJSON = c.SpecJSON
			}
		}
		out = append(out, e)
	}
	if out == nil {
		out = []entry{}
	}
	buf, err := json.Marshal(out)
	return string(buf), err
}

// MarkWorkerRecovered 是认养成功落账;sentry 角色由 Kotlin 先经
// attach+state() 对账,身份不符或状态回退(新进程冒充)应走 MarkWorkerDead。
func (s *Supervisor) MarkWorkerRecovered(workerID string) error {
	return s.store.markWorker(context.Background(), workerID, WorkerReady, 0)
}

// AdoptSentry 对比存活进程回报与持久状态,防止新进程冒充已有内核。
func (s *Supervisor) AdoptSentry(workerID, reportedWorkerID, reportedContainerID string, state, exitCode, pid int64) error {
	ctx := context.Background()
	w, err := s.store.worker(ctx, workerID)
	if err != nil {
		return err
	}
	if w == nil || w.Role != RoleSentry || w.ID != reportedWorkerID || w.ContainerID != reportedContainerID {
		return fmt.Errorf("supervisor: sentry 身份不符")
	}
	row, err := s.store.container(ctx, w.ContainerID)
	if err != nil {
		return err
	}
	if row == nil {
		return ErrNotFound
	}
	if row.SentryWork != "" && row.SentryWork != w.ID {
		return ErrConflict
	}
	if (row.Status == ContainerStopped && state != ContainerStopped) || state < ContainerCreated || state > ContainerStopped || ((row.Status == ContainerRunning || row.Status == ContainerPaused) && state == ContainerCreated) {
		return fmt.Errorf("supervisor: sentry 状态回退")
	}
	if err := s.RebuildContainer(w.ContainerID, workerID, state, exitCode); err != nil {
		return err
	}
	if err := s.MarkWorkerPid(workerID, pid); err != nil {
		return err
	}
	return s.MarkWorkerRecovered(workerID)
}

func (s *Supervisor) ShouldAdoptWorker(workerID string) bool {
	ctx := context.Background()
	w, err := s.store.worker(ctx, workerID)
	if err != nil || w == nil || w.ContainerID == "" || s.GetContainer(w.ContainerID) == nil {
		return false
	}
	container, err := s.store.container(ctx, w.ContainerID)
	return err == nil && container != nil && container.Status != ContainerStopped
}

// MarkWorkerPid 登记宿主 PID;初始化就绪由独立的状态提交确认。
func (s *Supervisor) MarkWorkerPid(workerID string, pid int64) error {
	return s.store.setWorkerPid(context.Background(), workerID, int(pid))
}

// PidAliveOwned 报告 pid 是否被存活 worker 行持有(pid 复用第二层防护)。
func (s *Supervisor) PidAliveOwned(pid int64) bool {
	owned, err := s.store.pidOwnedByLiveWorker(context.Background(), int(pid))
	return err == nil && owned
}

// MarkHostBinding 仅持久保存宿主标识,不解析或选择它。
func (s *Supervisor) MarkHostBinding(workerID, binding string) error {
	return s.store.setHostBinding(context.Background(), workerID, binding)
}

func (s *Supervisor) PidOfBindingOthers(binding, excludeWorkerID string) int64 {
	pid, err := s.store.pidOfBindingOthers(context.Background(), binding, excludeWorkerID)
	if err != nil {
		return 0
	}
	return int64(pid)
}

// PidOwnedByOther 防止陈旧 worker 身份处死同 PID 的新进程。
func (s *Supervisor) PidOwnedByOther(workerID string, pid int64) bool {
	workers, err := s.store.workers(context.Background())
	if err != nil {
		return true
	}
	for _, worker := range workers {
		if worker.ID != workerID && worker.PID == int(pid) && worker.State != WorkerDead {
			return true
		}
	}
	return false
}

func (s *Supervisor) PidOfWorker(workerID string) int64 {
	pid, err := s.store.pidOfWorker(context.Background(), workerID)
	if err != nil {
		return 0
	}
	return int64(pid)
}

// MarkWorkerDead 处理 worker 死亡(Kotlin 死亡回调/reap/认养失败):
// 落库;sentry 死亡传播为容器死亡并广播 onExit。
func (s *Supervisor) MarkWorkerDead(workerID string) {
	ctx := context.Background()
	w, err := s.store.worker(ctx, workerID)
	if err != nil || w == nil || w.State == WorkerDead {
		return
	}
	_ = s.store.markWorker(ctx, workerID, WorkerDead, 0)
	if w.Role == RoleSentry && w.ContainerID != "" {
		row, err := s.store.container(ctx, w.ContainerID)
		if err != nil || row == nil || (row.SentryWork != "" && row.SentryWork != w.ID) {
			return
		}
		if row.Status != ContainerStopped {
			_ = s.store.setContainerState(ctx, w.ContainerID,
				[]int{ContainerCreating, ContainerCreated, ContainerRunning, ContainerPaused}, ContainerStopped, 137)
			row, err = s.store.container(ctx, w.ContainerID)
		}
		if err == nil && row != nil && row.Status == ContainerStopped {
			if c := s.GetContainer(w.ContainerID); c != nil {
				c.fireExit(row.ExitCode)
			}
		}
	}
}

// DeathPeers 由 Go 决定 sentry 死亡后的回收范围。Kotlin 仅执行
// 返回的 worker 身份列表,不在宿主层重复推导父子业务关系。
func (s *Supervisor) DeathPeers(workerID string) (string, error) {
	ctx := context.Background()
	worker, err := s.store.worker(ctx, workerID)
	if err != nil {
		return "", err
	}
	if worker == nil || worker.Role != RoleSentry || worker.ContainerID == "" {
		return "[]", nil
	}
	workers, err := s.store.workers(ctx)
	if err != nil {
		return "", err
	}
	peers := []string{}
	for _, peer := range workers {
		if peer.ID != workerID && peer.ParentID == workerID && peer.State != WorkerDead {
			peers = append(peers, peer.ID)
		}
	}
	data, err := json.Marshal(peers)
	return string(data), err
}

func (s *Supervisor) GetContainer(id string) *Container {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.containers[id]
}

func (s *Supervisor) ListContainers() (string, error) {
	rows, err := s.store.containers(context.Background())
	if err != nil {
		return "", err
	}
	type info struct {
		ContainerID    string `json:"containerId"`
		State          int    `json:"state"`
		ExitCode       int32  `json:"exitCode"`
		SentryWorkerID string `json:"sentryWorkerId"`
	}
	infos := make([]info, 0, len(rows))
	for _, r := range rows {
		infos = append(infos, info{r.ID, r.Status, r.ExitCode, r.SentryWork})
	}
	out, err := json.Marshal(infos)
	return string(out), err
}

func (s *Supervisor) ListWorkers() (string, error) {
	workers, err := s.store.workers(context.Background())
	if err != nil {
		return "", err
	}
	type info struct {
		WorkerID    string `json:"workerId"`
		HostBinding string `json:"hostBinding"`
		Role        string `json:"role"`
		ContainerID string `json:"containerId"`
		PID         int    `json:"pid"`
		State       int    `json:"state"`
		UID         int    `json:"uid"`
		InstanceID  string `json:"instanceId"`
		Kind        string `json:"processKind"`
	}
	infos := make([]info, 0, len(workers))
	for _, w := range workers {
		infos = append(infos, info{w.ID, w.HostBinding, w.Role, w.ContainerID, w.PID, w.State, w.UID, w.InstanceID, w.Kind})
	}
	out, err := json.Marshal(infos)
	return string(out), err
}

// RegisterWorkerIdentity 的 UID/PID 只能由 Kotlin 在 Binder 入向线程采集。
// 同一 worker 身份首次登记后不可改写,Supervisor 重启仍核对旧实例。
func (s *Supervisor) RegisterWorkerIdentity(workerID, requestID, containerID, role, instanceID, kind string, uid, pid int64) error {
	if uid < 0 || pid <= 0 || len(instanceID) != 36 {
		return ErrConflict
	}
	expected := "system"
	if role == RoleExecutor {
		expected = "sandbox"
	}
	if kind != expected || (role != RoleExecutor && role != RoleSentry && role != RoleGofer) {
		return ErrConflict
	}
	result, err := s.store.db.ExecContext(context.Background(), `UPDATE workers SET uid=?,pid=?,instance_id=?,process_kind=?
        WHERE worker_id=? AND request_id=? AND container_id=? AND role=? AND state<>2
        AND ((instance_id='' AND uid=-1 AND (pid=0 OR pid=?)) OR (uid=? AND pid=? AND instance_id=? AND process_kind=?))`,
		uid, pid, instanceID, kind, workerID, requestID, containerID, role, pid, uid, pid, instanceID, kind)
	if err != nil {
		return err
	}
	if count, err := result.RowsAffected(); err != nil || count != 1 {
		return ErrConflict
	}
	return nil
}

// cachePath 从可信台账自动导出作用域,调用方没有目录/容器参数。
func (s *Supervisor) cachePath(uid, pid int64, key string) (string, error) {
	if len(key) != 106 || key[32] != '-' || key[65] != '-' || key[98] != '-' || key[102:] != ".a64" {
		return "", ErrConflict
	}
	for index, ch := range key[:102] {
		if index == 32 || index == 65 || index == 98 {
			continue
		}
		if !(ch >= '0' && ch <= '9' || ch >= 'a' && ch <= 'f') {
			return "", ErrConflict
		}
	}
	var owner string
	err := s.store.db.QueryRowContext(context.Background(), `SELECT parent_worker_id FROM workers
        WHERE uid=? AND pid=? AND process_kind='sandbox' AND role='executor' AND state<>2 AND instance_id<>''`, uid, pid).Scan(&owner)
	if err != nil || owner == "" {
		return "", ErrConflict
	}
	scope := sha256.Sum256([]byte(owner))
	return filepath.Join(s.cacheRoot, hex.EncodeToString(scope[:]), key), nil
}

// OpenCacheRead 返回只读 FD 的所有权。未命中及暂不可用均为 -1。
func (s *Supervisor) OpenCacheRead(uid, pid int64, key string) int64 {
	path, err := s.cachePath(uid, pid, key)
	if err != nil {
		return -1
	}
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	if s.cacheClosing {
		return -1
	}
	if _, exists := s.cacheFiles[path]; !exists {
		return -1
	}
	file, err := os.Open(path)
	if err != nil {
		return -1
	}
	defer file.Close()
	var instance string
	if err := s.store.db.QueryRowContext(context.Background(), `SELECT instance_id FROM workers WHERE uid=? AND pid=? AND role='executor' AND state<>2`, uid, pid).Scan(&instance); err != nil {
		return -1
	}
	dir := filepath.Dir(path)
	if s.cacheReaders[dir] == nil {
		s.cacheReaders[dir] = make(map[string]struct{})
	}
	if _, exists := s.cacheReaders[dir][instance]; !exists {
		s.cacheReaders[dir][instance] = struct{}{}
		if s.saveCacheReaders(dir) != nil {
			delete(s.cacheReaders[dir], instance)
			return -1
		}
	}
	fd, err := unix.Dup(int(file.Fd()))
	if err != nil {
		return -1
	}
	unix.CloseOnExec(fd)
	now := time.Now()
	entry := s.cacheFiles[path]
	entry.accessed = now
	s.cacheFiles[path] = entry
	return int64(fd)
}

// OpenCacheWrite 只交付管道写端;后台收完整记录再原子入库。
func (s *Supervisor) OpenCacheWrite(uid, pid int64, key string) int64 {
	path, err := s.cachePath(uid, pid, key)
	if err != nil {
		return -1
	}
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	if s.cacheClosing {
		return -1
	}
	select {
	case s.cacheUploads <- struct{}{}:
	default:
		return -1
	}
	reader, writer, err := os.Pipe()
	if err != nil {
		<-s.cacheUploads
		return -1
	}
	if err = reader.SetReadDeadline(time.Now().Add(5 * time.Second)); err != nil {
		reader.Close()
		writer.Close()
		<-s.cacheUploads
		return -1
	}
	fd, err := unix.Dup(int(writer.Fd()))
	writer.Close()
	if err != nil {
		reader.Close()
		<-s.cacheUploads
		return -1
	}
	unix.CloseOnExec(fd)
	s.cacheJobs.Add(1)
	go s.receiveCache(reader, path, key)
	return int64(fd)
}

func (s *Supervisor) receiveCache(reader *os.File, path, key string) {
	defer s.cacheJobs.Done()
	defer func() { reader.Close(); <-s.cacheUploads }()
	done := make(chan struct{})
	defer close(done)
	go func() {
		select {
		case <-s.cacheStop:
			reader.Close()
		case <-done:
		}
	}()
	header := make([]byte, 128)
	if _, err := io.ReadFull(reader, header); err != nil {
		return
	}
	raw, packed := binary.LittleEndian.Uint64(header[16:24]), binary.LittleEndian.Uint64(header[24:32])
	keyHash := sha256.Sum256([]byte(key))
	headHash := sha256.Sum256(header[:96])
	if string(header[:8]) != "A64DBT07" || binary.LittleEndian.Uint32(header[8:12]) != 7 || binary.LittleEndian.Uint32(header[12:16]) != 0 ||
		raw == 0 || raw > 64<<20 || packed == 0 || packed > 16<<20 || !bytes.Equal(header[32:64], keyHash[:]) || !bytes.Equal(header[96:], headHash[:]) {
		return
	}
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0700); err != nil {
		return
	}
	file, err := os.CreateTemp(dir, ".upload-*.tmp")
	if err != nil {
		return
	}
	temporary := file.Name()
	defer func() { file.Close(); os.Remove(temporary); os.Remove(dir) }()
	if _, err = file.Write(header); err != nil {
		return
	}
	digest := sha256.New()
	if _, err = io.CopyN(io.MultiWriter(file, digest), reader, int64(packed)); err != nil {
		return
	}
	var extra [1]byte
	count, err := reader.Read(extra[:])
	if count != 0 || err != io.EOF || !bytes.Equal(header[64:96], digest.Sum(nil)) {
		return
	}
	if err = file.Sync(); err != nil {
		return
	}
	if err = file.Close(); err != nil {
		return
	}
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	if s.cacheClosing {
		return
	}
	if old, err := os.ReadFile(path); err == nil && len(old) == 128+int(packed) && bytes.Equal(old[:128], header) && s.validCachePayload(old[128:], header[64:96]) {
		// 相同完整性头对应相同内容;保留原 inode,不制造隐藏的活 FD 占用。
		return
	}
	charge := ((int64(len(header)) + int64(packed) + 4095) / 4096) * 4096
	if !s.trimCache(charge) {
		return
	}
	if _, err := os.Stat(path); err == nil && len(s.cacheReaders[dir]) > 0 {
		retired, err := os.CreateTemp(dir, ".retired-*.a64")
		if err != nil {
			return
		}
		retiredPath := retired.Name()
		retired.Close()
		os.Remove(retiredPath)
		if err = os.Rename(path, retiredPath); err != nil {
			return
		}
		s.cacheFiles[retiredPath] = s.cacheFiles[path]
		delete(s.cacheFiles, path)
	}
	if err = os.Rename(temporary, path); err != nil {
		return
	}
	if old, exists := s.cacheFiles[path]; exists {
		s.cacheUsed -= old.size
	}
	s.cacheFiles[path] = cacheFile{charge, time.Now()}
	s.cacheUsed += charge
	// durable 目录同步不阻塞其他冷读取。rename 已原子完成。
	s.cacheMu.Unlock()
	if directory, err := os.Open(dir); err == nil {
		_ = directory.Sync()
		directory.Close()
	}
	s.cacheMu.Lock()

}

func (s *Supervisor) validCachePayload(payload, expected []byte) bool {
	digest := sha256.Sum256(payload)
	return bytes.Equal(digest[:], expected)
}

// 调用者持 cacheMu。含潜在活 FD 的命名空间不 unlink,替换旧 inode
// 也留在同一预算内。无法腾出容量时丢弃上传,不突破缓存上限。
func (s *Supervisor) trimCache(reserved int64) bool {
	if reserved > s.cacheBudget {
		return false
	}
	if s.cacheUsed+reserved <= s.cacheBudget {
		return true
	}
	var paths []string
	for path := range s.cacheFiles {
		if len(s.cacheReaders[filepath.Dir(path)]) == 0 {
			paths = append(paths, path)
		}
	}
	sort.Slice(paths, func(i, j int) bool { return s.cacheFiles[paths[i]].accessed.Before(s.cacheFiles[paths[j]].accessed) })
	target := s.cacheBudget*4/5 - reserved
	if target < 0 {
		target = 0
	}
	for _, path := range paths {
		if s.cacheUsed <= target {
			break
		}
		if err := os.Remove(path); err == nil || os.IsNotExist(err) {
			s.cacheUsed -= s.cacheFiles[path].size
			delete(s.cacheFiles, path)
			_ = os.Remove(filepath.Dir(path))
		}
	}
	return s.cacheUsed+reserved <= s.cacheBudget
}

func (s *Supervisor) saveCacheReaders(dir string) error {
	var ids []string
	for id := range s.cacheReaders[dir] {
		ids = append(ids, id)
	}
	if len(ids) == 0 {
		return os.Remove(filepath.Join(dir, ".readers"))
	}
	sort.Strings(ids)
	data, _ := json.Marshal(ids)
	file, err := os.CreateTemp(dir, ".readers-*.tmp")
	if err != nil {
		return err
	}
	path := file.Name()
	defer func() { file.Close(); os.Remove(path) }()
	if _, err = file.Write(data); err != nil {
		return err
	}
	if err = file.Sync(); err != nil {
		return err
	}
	if err = file.Close(); err != nil {
		return err
	}
	if err = os.Rename(path, filepath.Join(dir, ".readers")); err != nil {
		return err
	}
	directory, err := os.Open(dir)
	if err != nil {
		return err
	}
	defer directory.Close()
	return directory.Sync()
}

// 只由 Kotlin 在真实 Binder 死亡后调用。请求停止不能归还读 FD 预算。
func (s *Supervisor) CacheReaderDied(instanceID string) {
	s.cacheMu.Lock()
	defer s.cacheMu.Unlock()
	for dir, readers := range s.cacheReaders {
		if _, exists := readers[instanceID]; !exists {
			continue
		}
		delete(readers, instanceID)
		if s.saveCacheReaders(dir) != nil {
			readers[instanceID] = struct{}{}
			continue
		}
		if len(readers) == 0 {
			delete(s.cacheReaders, dir)
		}
	}
}

func (s *Supervisor) ParentWorkerID(workerID string) (string, error) {
	worker, err := s.store.worker(context.Background(), workerID)
	if err != nil {
		return "", err
	}
	if worker == nil {
		return "", ErrNotFound
	}
	return worker.ParentID, nil
}

// 仅当已请求终结的 Sandbox 仍被在役 Sentry 保留时升级回收。
// Kotlin 执行宿主动作,不自行选择业务上的父容器。
func (s *Supervisor) RetirementBlocker(workerID string) (string, error) {
	w, err := s.store.worker(context.Background(), workerID)
	if err != nil {
		return "", err
	}
	if w == nil || w.Role != RoleExecutor || w.State != WorkerDead {
		return "", nil
	}
	parent, err := s.store.worker(context.Background(), w.ParentID)
	if err != nil {
		return "", err
	}
	if parent != nil && parent.Role == RoleSentry && parent.State != WorkerDead {
		return parent.ID, nil
	}
	return "", nil
}
