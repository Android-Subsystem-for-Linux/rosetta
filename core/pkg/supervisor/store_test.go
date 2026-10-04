package supervisor

import (
	"bytes"
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestWorkerDriverIdentitySurvivesSupervisorReplacement(t *testing.T) {
	root := t.TempDir()
	sup, err := New(root)
	if err != nil {
		t.Fatal(err)
	}
	ticket, err := sup.BeginCreateContainer("identity", "{}")
	if err != nil {
		t.Fatal(err)
	}
	instance := "00000000-0000-0000-0000-000000000001"
	register := func(s *Supervisor, uid, pid int64, id string) error {
		return s.RegisterWorkerIdentity(ticket.WorkerID, ticket.RequestID, ticket.ContainerID,
			ticket.Role, id, "system", uid, pid)
	}
	if err = register(sup, 10001, 1234, instance); err != nil {
		t.Fatal(err)
	}
	if register(sup, 10002, 1234, instance) == nil || register(sup, 10001, 1235, instance) == nil {
		t.Fatal("accepted different UID or PID")
	}
	if err = sup.Close(); err != nil {
		t.Fatal(err)
	}
	fresh, err := New(root)
	if err != nil {
		t.Fatal(err)
	}
	defer fresh.Close()
	if err = register(fresh, 10001, 1234, instance); err != nil {
		t.Fatal(err)
	}
	if register(fresh, 10001, 1234, "00000000-0000-0000-0000-000000000002") == nil {
		t.Fatal("accepted replacement generation")
	}
	fresh.MarkWorkerDead(ticket.WorkerID)
	if register(fresh, 10001, 1234, instance) == nil {
		t.Fatal("accepted dead instance")
	}
}

func TestSandboxCachePipePublicationAndScope(t *testing.T) {
	sup, err := New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer sup.Close()
	// 固定身份只检验 Go 存储,不冒充 Binder isolated 验证。
	for index := 0; index < 2; index++ {
		ticket, err := sup.BeginCreateContainer(fmt.Sprint("cache-", index), "{}")
		if err != nil {
			t.Fatal(err)
		}
		child, err := sup.NewSentrySession(ticket.ContainerID, ticket.WorkerID).BeginSpawnAddressSpace()
		if err != nil {
			t.Fatal(err)
		}
		if err = sup.RegisterWorkerIdentity(child.WorkerID, child.RequestID, child.ContainerID,
			child.Role, fmt.Sprintf("00000000-0000-0000-0000-%012d", index+1),
			"sandbox", int64(99001+index), int64(2001+index)); err != nil {
			t.Fatal(err)
		}
	}
	key := strings.Repeat("0", 32) + "-" + strings.Repeat("1", 32) + "-" + strings.Repeat("2", 32) + "-004.a64"
	if sup.OpenCacheWrite(99001, 9999, key) >= 0 || sup.OpenCacheWrite(99001, 2001, "../escaped") >= 0 {
		t.Fatal("accepted unregistered caller or path")
	}
	payload := []byte("transport-record-payload")
	header := make([]byte, 128)
	copy(header, "A64DBT07")
	binary.LittleEndian.PutUint32(header[8:], 7)
	binary.LittleEndian.PutUint64(header[16:], 100)
	binary.LittleEndian.PutUint64(header[24:], uint64(len(payload)))
	kh, ph := sha256.Sum256([]byte(key)), sha256.Sum256(payload)
	copy(header[32:], kh[:])
	copy(header[64:], ph[:])
	hh := sha256.Sum256(header[:96])
	copy(header[96:], hh[:])
	record := append(header, payload...)
	upload := func(data []byte) {
		fd := sup.OpenCacheWrite(99001, 2001, key)
		if fd < 0 {
			t.Fatal("upload unavailable")
		}
		file := os.NewFile(uintptr(fd), "cache-test-writer")
		if _, err := file.Write(data); err != nil {
			t.Fatal(err)
		}
		file.Close()
		sup.cacheJobs.Wait()
	}
	upload(record[:135])
	if sup.OpenCacheRead(99001, 2001, key) >= 0 {
		t.Fatal("published incomplete record")
	}
	upload(record)
	fd := sup.OpenCacheRead(99001, 2001, key)
	if fd < 0 {
		t.Fatal("missing complete record")
	}
	reader := os.NewFile(uintptr(fd), "cache-test-reader")
	defer reader.Close()
	corrupt := append([]byte(nil), record...)
	corrupt[len(corrupt)-1] ^= 1
	upload(corrupt)
	content, err := io.ReadAll(reader)
	if err != nil || string(content) != string(record) {
		t.Fatal("corrupt upload replaced record", err)
	}
	if sup.OpenCacheRead(99002, 2002, key) >= 0 {
		t.Fatal("shared cache across sentry scopes")
	}
	path, err := sup.cachePath(99001, 2001, key)
	if err != nil {
		t.Fatal(err)
	}
	if err = os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if _, err = reader.Seek(0, 0); err != nil {
		t.Fatal(err)
	}
	if content, err = io.ReadAll(reader); err != nil || string(content) != string(record) {
		t.Fatal("unlinked read FD invalidated")
	}
	temporary, err := filepath.Glob(filepath.Join(filepath.Dir(path), "*.tmp"))
	if err != nil || len(temporary) != 0 {
		t.Fatal("left partial uploads", temporary, err)
	}
}

func openTestStore(t *testing.T) *store {
	t.Helper()
	db, err := sql.Open("sqlite", "file:"+t.Name()+"?mode=memory&cache=shared&_pragma=journal_mode(WAL)&_pragma=busy_timeout(5000)")
	if err != nil {
		t.Fatal(err)
	}
	db.SetMaxOpenConns(1)
	s := &store{db: db}
	for _, statement := range []string{
		`CREATE TABLE workers (
			worker_id TEXT PRIMARY KEY, host_binding TEXT NOT NULL DEFAULT '', role TEXT NOT NULL,
			container_id TEXT NOT NULL DEFAULT '', parent_worker_id TEXT NOT NULL DEFAULT '', pid INTEGER NOT NULL DEFAULT 0,
            uid INTEGER NOT NULL DEFAULT -1, instance_id TEXT NOT NULL DEFAULT '', process_kind TEXT NOT NULL DEFAULT '',
			state INTEGER NOT NULL DEFAULT 0, request_id TEXT NOT NULL DEFAULT '',
			native_threads INTEGER NOT NULL DEFAULT 0)`,
		`CREATE UNIQUE INDEX one_live_host_binding ON workers(host_binding) WHERE state <> 2 AND host_binding <> ''`,
		`CREATE TABLE containers (
			id TEXT PRIMARY KEY, spec_json TEXT NOT NULL, status INTEGER NOT NULL DEFAULT 0,
			exit_code INTEGER NOT NULL DEFAULT 0, sentry_worker_id TEXT NOT NULL DEFAULT '', logical_capacity INTEGER NOT NULL DEFAULT 0)`,
	} {
		if _, err := db.Exec(statement); err != nil {
			t.Fatal(err)
		}
	}
	t.Cleanup(func() { _ = s.Close() })
	return s
}

func TestHostBindingOwnership(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()
	w1 := &Worker{ID: "w1", Role: RoleSentry}
	w2 := &Worker{ID: "w2", Role: RoleExecutor}
	if err := s.createWorker(ctx, w1); err != nil {
		t.Fatal(err)
	}
	if err := s.createWorker(ctx, w2); err != nil {
		t.Fatal(err)
	}
	if err := s.setHostBinding(ctx, "w1", "opaque-a"); err != nil {
		t.Fatal(err)
	}
	if err := s.setHostBinding(ctx, "w2", "opaque-a"); err == nil {
		t.Fatal("两个存活 worker 不得拥有同一宿主绑定")
	}
	// 死亡 worker 的绑定可由宿主重新交付。
	if err := s.markWorker(ctx, "w1", WorkerDead, 0); err != nil {
		t.Fatal(err)
	}
	w3 := &Worker{ID: "w3", Role: RoleGofer}
	if err := s.createWorker(ctx, w3); err != nil {
		t.Fatal(err)
	}
	if err := s.setHostBinding(ctx, "w3", "opaque-a"); err != nil {
		t.Fatal(err)
	}
}

func TestCreateContainerDuplicate(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()
	row := ContainerRow{ID: "c1", SpecJSON: "{}"}
	if err := s.createContainer(ctx, row); err != nil {
		t.Fatal(err)
	}
	if err := s.createContainer(ctx, row); err != ErrExists {
		t.Fatalf("重复创建未报 ErrExists: %v", err)
	}
}

func TestSetContainerStateTransitions(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()
	if err := s.createContainer(ctx, ContainerRow{ID: "c1", SpecJSON: "{}"}); err != nil {
		t.Fatal(err)
	}
	if err := s.setContainerState(ctx, "c1", []int{ContainerCreating}, ContainerCreated, 0); err != nil {
		t.Fatal(err)
	}
	if err := s.setContainerState(ctx, "c1", []int{ContainerCreating}, ContainerRunning, 0); err != ErrConflict {
		t.Fatalf("过期迁移未报冲突: %v", err)
	}
	if err := s.setContainerState(ctx, "c1", []int{ContainerCreated, ContainerRunning, ContainerPaused}, ContainerStopped, 42); err != nil {
		t.Fatal(err)
	}
	row, err := s.container(ctx, "c1")
	if err != nil || row == nil {
		t.Fatal(err)
	}
	if row.Status != ContainerStopped || row.ExitCode != 42 {
		t.Fatalf("停止状态/退出码错误: %+v", row)
	}
}

func TestBeginFinishCreateContainer(t *testing.T) {
	sup, err := New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer sup.Close()
	ticket, err := sup.BeginCreateContainer("c1", `{"ociVersion":"1.0.0"}`)
	if err != nil {
		t.Fatal(err)
	}
	params := ticket
	if params.Role != RoleSentry || params.WorkerID == "" || params.SpecJSON == "" {
		t.Fatalf("ticket 参数错误: %+v", params)
	}
	c, err := sup.FinishCreateContainer("c1", params.WorkerID)
	if err != nil {
		t.Fatal(err)
	}
	var st struct {
		State int `json:"state"`
	}
	stateJSON, err := c.State()
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal([]byte(stateJSON), &st); err != nil {
		t.Fatal(err)
	}
	if st.State != ContainerCreated {
		t.Fatalf("finish 后应为 created: %d", st.State)
	}
	// sentry 死亡 ⇒ 容器 stopped + onExit 广播。
	listener := &exitRec{}
	c.AddExitListener(listener)
	sup.MarkWorkerDead(params.WorkerID)
	if err := json.Unmarshal([]byte(mustState(t, c)), &st); err != nil {
		t.Fatal(err)
	}
	if st.State != ContainerStopped {
		t.Fatalf("sentry 死后应为 stopped: %d", st.State)
	}
	if listener.code != 137 {
		t.Fatalf("onExit 未广播 137: %d", listener.code)
	}
}

type exitRec struct{ code int64 }

func (r *exitRec) NotifyExit(code int64) { r.code = code }

func mustState(t *testing.T, c *Container) string {
	t.Helper()
	s, err := c.State()
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func TestCommitCapacityAnchors(t *testing.T) {
	sup, err := New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer sup.Close()
	ticket, err := sup.BeginCreateContainer("c1", "{}")
	if err != nil {
		t.Fatal(err)
	}
	session := sup.NewSentrySession("c1", ticket.WorkerID)
	if err := session.CommitCapacity(1 << 40); err != nil {
		t.Fatal(err)
	}
	if err := session.CommitCapacity(1 << 40); err != nil {
		t.Fatal(err)
	}
	if err := session.CommitCapacity(1 << 30); err == nil ||
		!strings.Contains(err.Error(), "低于锚") {
		t.Fatalf("小容量未被锚拒绝: %v", err)
	}
	if err := session.CommitCapacity(0); err == nil {
		t.Fatal("零容量未被拒绝")
	}
}

func TestRecoverListJoinsSpec(t *testing.T) {
	sup, err := New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer sup.Close()
	ticket, err := sup.BeginCreateContainer("c1", `{"ociVersion":"1.0.0"}`)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := sup.FinishCreateContainer("c1", workerIDOf(t, ticket)); err != nil {
		t.Fatal(err)
	}
	out, err := sup.RecoverList()
	if err != nil {
		t.Fatal(err)
	}
	var entries []struct {
		WorkerID string `json:"workerId"`
		SpecJSON string `json:"specJson"`
	}
	if err := json.Unmarshal([]byte(out), &entries); err != nil {
		t.Fatal(err)
	}
	if len(entries) != 1 || entries[0].SpecJSON == "" {
		t.Fatalf("认养清单缺 specJson: %s", out)
	}
}

func workerIDOf(t *testing.T, ticket *SpawnTicket) string {
	t.Helper()
	return ticket.WorkerID
}

func TestCapacityReplyUsesCommittedLimit(t *testing.T) {
	sup, err := New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer sup.Close()
	ticket, err := sup.BeginCreateContainer("capacity-reply", "{}")
	if err != nil {
		t.Fatal(err)
	}
	session := sup.NewSentrySession("capacity-reply", ticket.WorkerID)
	if err := session.CommitCapacity(8 << 30); err != nil {
		t.Fatal(err)
	}
	if err := session.CommitCapacity(16 << 30); err != nil {
		t.Fatal(err)
	}
	limit, err := session.LogicalCapacity()
	if err != nil {
		t.Fatal(err)
	}
	if limit != 8<<30 {
		t.Fatalf("大物理窗口改写了既有逻辑承诺: %d", limit)
	}
}

func TestLateStartDoesNotReviveExitedContainer(t *testing.T) {
	sup, err := New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer sup.Close()
	ticket, err := sup.BeginCreateContainer("late-start", "{}")
	if err != nil {
		t.Fatal(err)
	}
	container, err := sup.FinishCreateContainer("late-start", ticket.WorkerID)
	if err != nil {
		t.Fatal(err)
	}
	sup.NewSentrySession("late-start", ticket.WorkerID).ContainerExited(42)
	if err := container.MarkRunning(); err == nil {
		t.Fatal("迟到的启动回执复活了已退出容器")
	}
	row, err := sup.store.container(context.Background(), "late-start")
	if err != nil {
		t.Fatal(err)
	}
	if row.Status != ContainerStopped || row.ExitCode != 42 {
		t.Fatalf("终态被覆盖: %+v", row)
	}
}

func TestDeleteRemovesContainerReference(t *testing.T) {
	sup, err := New(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	defer sup.Close()
	ticket, err := sup.BeginCreateContainer("delete-reference", "{}")
	if err != nil {
		t.Fatal(err)
	}
	container, err := sup.FinishCreateContainer("delete-reference", ticket.WorkerID)
	if err != nil {
		t.Fatal(err)
	}
	if err := container.Delete(); err != nil {
		t.Fatal(err)
	}
	if sup.GetContainer("delete-reference") != nil {
		t.Fatal("删除后仍能拿到已销毁的容器对象")
	}
}

func TestSentryDeathClosesSpawnAndDoesNotTouchNextContainerGeneration(t *testing.T) {
	st := openTestStore(t)
	sup := &Supervisor{store: st, containers: map[string]*Container{}}
	ticket, err := sup.BeginCreateContainer("c", "{}")
	if err != nil {
		t.Fatal(err)
	}
	session := sup.NewSentrySession("c", ticket.WorkerID)
	executor, err := session.BeginSpawnAddressSpace()
	if err != nil {
		t.Fatal(err)
	}
	gofer, err := session.BeginSpawnGofer()
	if err != nil {
		t.Fatal(err)
	}
	sup.MarkWorkerDead(ticket.WorkerID)
	encoded, err := sup.DeathPeers(ticket.WorkerID)
	if err != nil {
		t.Fatal(err)
	}
	var peers []string
	if err := json.Unmarshal([]byte(encoded), &peers); err != nil {
		t.Fatal(err)
	}
	found := map[string]bool{}
	for _, id := range peers {
		found[id] = true
	}
	if len(found) != 2 || !found[executor.WorkerID] || !found[gofer.WorkerID] {
		t.Fatalf("回收范围错误: %s", encoded)
	}
	if _, err := session.BeginSpawnAddressSpace(); err != ErrConflict {
		t.Fatalf("死亡之后仍允许 spawn: %v", err)
	}
	if err := sup.GetContainer("c").Delete(); err != nil {
		t.Fatal(err)
	}
	fresh, err := sup.BeginCreateContainer("c", "{}")
	if err != nil {
		t.Fatal(err)
	}
	sup.MarkWorkerDead(ticket.WorkerID)
	row, err := st.container(context.Background(), "c")
	if err != nil || row.SentryWork != fresh.WorkerID || row.Status != ContainerCreating {
		t.Fatalf("旧死亡回调污染新容器: %+v %v", row, err)
	}
	encoded, err = sup.DeathPeers(ticket.WorkerID)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(encoded, fresh.WorkerID) {
		t.Fatalf("旧回调收割新世代: %s", encoded)
	}
	if _, err := session.BeginSpawnAddressSpace(); err != ErrConflict {
		t.Fatalf("旧会话加入了新世代: %v", err)
	}
	session.ContainerExited(99)
	row, err = st.container(context.Background(), "c")
	if err != nil || row.Status != ContainerCreating || row.ExitCode != 0 {
		t.Fatalf("旧会话覆盖新终态: %+v %v", row, err)
	}
}

func TestRecordedExitCodeWinsOverLateSentryDeath(t *testing.T) {
	st := openTestStore(t)
	sup := &Supervisor{store: st, containers: map[string]*Container{}}
	ticket, err := sup.BeginCreateContainer("c", "{}")
	if err != nil {
		t.Fatal(err)
	}
	sup.NewSentrySession("c", ticket.WorkerID).ContainerExited(17)
	sup.MarkWorkerDead(ticket.WorkerID)
	row, err := st.container(context.Background(), "c")
	if err != nil || row.Status != ContainerStopped || row.ExitCode != 17 {
		t.Fatalf("退出码被死亡回调覆盖: %+v %v", row, err)
	}
	if err := sup.AdoptSentry(ticket.WorkerID, ticket.WorkerID, "c", ContainerRunning, 0, 123); err == nil {
		t.Fatal("认养复活了已停止的容器")
	}
}

// CacheScenario 只驱动公开的 FD 接口,不模拟读写结果或替代存储。
type cacheScenario struct {
	t        *testing.T
	root     string
	sup      *Supervisor
	instance string
}

func (c *cacheScenario) setup(t *testing.T) {
	c.t = t
	c.root = t.TempDir()
	c.instance = "00000000-0000-0000-0000-000000000099"
	var err error
	c.sup, err = New(c.root)
	if err != nil {
		t.Fatal(err)
	}
	parent, err := c.sup.BeginCreateContainer("scope", "{}")
	if err != nil {
		t.Fatal(err)
	}
	child, err := c.sup.NewSentrySession(parent.ContainerID, parent.WorkerID).BeginSpawnAddressSpace()
	if err != nil {
		t.Fatal(err)
	}
	if err = c.sup.RegisterWorkerIdentity(child.WorkerID, child.RequestID, child.ContainerID, child.Role, c.instance, "sandbox", 99099, 2099); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { c.sup.Close() })
}
func (c *cacheScenario) key(index int) string {
	return fmt.Sprintf("%032x-%032x-%032x-004.a64", 1, 2, index)
}
func (c *cacheScenario) record(key string, payload []byte) []byte {
	h := make([]byte, 128)
	copy(h, "A64DBT07")
	binary.LittleEndian.PutUint32(h[8:], 7)
	binary.LittleEndian.PutUint64(h[16:], 100)
	binary.LittleEndian.PutUint64(h[24:], uint64(len(payload)))
	k, p := sha256.Sum256([]byte(key)), sha256.Sum256(payload)
	copy(h[32:], k[:])
	copy(h[64:], p[:])
	digest := sha256.Sum256(h[:96])
	copy(h[96:], digest[:])
	return append(h, payload...)
}
func (c *cacheScenario) upload(key string, record []byte) {
	fd := c.sup.OpenCacheWrite(99099, 2099, key)
	if fd < 0 {
		c.t.Fatal("no upload FD")
	}
	f := os.NewFile(uintptr(fd), "test-upload")
	if _, err := f.Write(record); err != nil {
		c.t.Fatal(err)
	}
	f.Close()
	c.sup.cacheJobs.Wait()
}
func (c *cacheScenario) read(key string) *os.File {
	fd := c.sup.OpenCacheRead(99099, 2099, key)
	if fd < 0 {
		return nil
	}
	return os.NewFile(uintptr(fd), "test-read")
}
func TestCachePinsBudgetSurviveSupervisorAndEndOnConfirmedDeath(t *testing.T) {
	var c cacheScenario
	c.setup(t)
	c.sup.cacheBudget = 4096
	a, b := c.key(1), c.key(2)
	first := c.record(a, []byte("first"))
	c.upload(a, first)
	reader := c.read(a)
	if reader == nil {
		t.Fatal("missing first")
	}
	c.upload(b, c.record(b, []byte("second")))
	if r := c.read(b); r != nil {
		r.Close()
		t.Fatal("evicted a live FD inode")
	}
	if err := c.sup.Close(); err != nil {
		t.Fatal(err)
	}
	var err error
	c.sup, err = New(c.root)
	if err != nil {
		t.Fatal(err)
	}
	c.sup.cacheBudget = 4096
	c.sup.CacheReaderDied("another-instance")
	c.upload(b, c.record(b, []byte("second")))
	if r := c.read(b); r != nil {
		r.Close()
		t.Fatal("lost pin during recovery")
	}
	data, err := io.ReadAll(reader)
	if err != nil || !bytes.Equal(data, first) {
		t.Fatal("old FD changed", err)
	}
	reader.Close()
	c.sup.CacheReaderDied(c.instance)
	c.upload(b, c.record(b, []byte("second")))
	r := c.read(b)
	if r == nil {
		t.Fatal("failed to reclaim dead reader")
	}
	r.Close()
}
func TestCacheUploadBoundCancellationAndPartialTimeout(t *testing.T) {
	var c cacheScenario
	c.setup(t)
	key := c.key(1)
	var writers []*os.File
	for i := 0; i < 8; i++ {
		fd := c.sup.OpenCacheWrite(99099, 2099, key)
		if fd < 0 {
			t.Fatal("premature limit")
		}
		writers = append(writers, os.NewFile(uintptr(fd), "held-upload"))
	}
	if fd := c.sup.OpenCacheWrite(99099, 2099, key); fd >= 0 {
		os.NewFile(uintptr(fd), "unexpected").Close()
		t.Fatal("no backpressure")
	}
	start := time.Now()
	c.sup.Close()
	if time.Since(start) > 2*time.Second {
		t.Fatal("cancellation waited for timeout")
	}
	for _, f := range writers {
		f.Close()
	}
	var err error
	c.sup, err = New(c.root)
	if err != nil {
		t.Fatal(err)
	}
	fd := c.sup.OpenCacheWrite(99099, 2099, key)
	if fd < 0 {
		t.Fatal("could not restart uploads")
	}
	f := os.NewFile(uintptr(fd), "partial")
	f.Write([]byte("A64"))
	start = time.Now()
	c.sup.cacheJobs.Wait()
	f.Close()
	if time.Since(start) > 7*time.Second {
		t.Fatal("partial upload was not bounded")
	}
	if r := c.read(key); r != nil {
		r.Close()
		t.Fatal("published partial record")
	}
}
func TestCacheConcurrentReplacementKeepsOldReadFDInBudget(t *testing.T) {
	var c cacheScenario
	c.setup(t)
	c.sup.cacheBudget = 3 * 4096
	key := c.key(1)
	first := c.record(key, []byte("first"))
	c.upload(key, first)
	old := c.read(key)
	if old == nil {
		t.Fatal("missing initial FD")
	}
	defer old.Close()
	var group sync.WaitGroup
	for _, word := range []string{"second", "third"} {
		fd := c.sup.OpenCacheWrite(99099, 2099, key)
		if fd < 0 {
			t.Fatal("no concurrent FD")
		}
		record := c.record(key, []byte(word))
		group.Add(1)
		go func(fd int64, record []byte) {
			defer group.Done()
			f := os.NewFile(uintptr(fd), "concurrent")
			defer f.Close()
			if _, err := f.Write(record); err != nil {
				t.Error(err)
			}
		}(fd, record)
	}
	group.Wait()
	c.sup.cacheJobs.Wait()
	got, err := io.ReadAll(old)
	if err != nil || !bytes.Equal(got, first) {
		t.Fatal("old inode changed")
	}
	c.sup.cacheMu.Lock()
	room := c.sup.trimCache(4096)
	c.sup.cacheMu.Unlock()
	if room {
		t.Fatal("unaccounted retired live inode")
	}
	current := c.read(key)
	if current == nil {
		t.Fatal("missing replacement")
	}
	defer current.Close()
	got, err = io.ReadAll(current)
	if err != nil || (string(got) != string(c.record(key, []byte("second"))) && string(got) != string(c.record(key, []byte("third")))) {
		t.Fatal("non-atomic replacement")
	}
}
