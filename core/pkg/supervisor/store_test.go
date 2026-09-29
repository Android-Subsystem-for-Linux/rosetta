package supervisor

import (
	"context"
	"database/sql"
	"encoding/json"
	"strings"
	"testing"
)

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
			worker_id TEXT PRIMARY KEY, slot INTEGER NOT NULL, role TEXT NOT NULL,
			container_id TEXT NOT NULL DEFAULT '', pid INTEGER NOT NULL DEFAULT 0,
			state INTEGER NOT NULL DEFAULT 0, request_id TEXT NOT NULL DEFAULT '',
			native_threads INTEGER NOT NULL DEFAULT 0)`,
		`CREATE UNIQUE INDEX one_live_slot ON workers(slot) WHERE state <> 2`,
		`CREATE TABLE containers (
			id TEXT PRIMARY KEY, spec_json TEXT NOT NULL, status INTEGER NOT NULL DEFAULT 0,
			exit_code INTEGER NOT NULL DEFAULT 0, sentry_worker_id TEXT NOT NULL DEFAULT '')`,
	} {
		if _, err := db.Exec(statement); err != nil {
			t.Fatal(err)
		}
	}
	t.Cleanup(func() { _ = s.Close() })
	return s
}

func TestAllocateSlotPicksLowestFree(t *testing.T) {
	s := openTestStore(t)
	ctx := context.Background()
	w1 := &Worker{ID: "w1", Role: RoleSentry}
	w2 := &Worker{ID: "w2", Role: RoleExecutor}
	if err := s.allocateSlot(ctx, w1); err != nil {
		t.Fatal(err)
	}
	if err := s.allocateSlot(ctx, w2); err != nil {
		t.Fatal(err)
	}
	if w1.Slot != 0 || w2.Slot != 1 {
		t.Fatalf("槽分配错误: %d %d", w1.Slot, w2.Slot)
	}
	// 死亡槽位必须可复用。
	if err := s.markWorker(ctx, "w1", WorkerDead, 0); err != nil {
		t.Fatal(err)
	}
	w3 := &Worker{ID: "w3", Role: RoleGofer}
	if err := s.allocateSlot(ctx, w3); err != nil {
		t.Fatal(err)
	}
	if w3.Slot != 0 {
		t.Fatalf("死亡槽位未复用: %d", w3.Slot)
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
	var params struct {
		WorkerID string `json:"workerId"`
		Role     string `json:"role"`
		SpecJSON string `json:"specJson"`
	}
	if err := json.Unmarshal([]byte(ticket.ParamsJson), &params); err != nil {
		t.Fatal(err)
	}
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
	session := sup.NewSentrySession("c1")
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
	var params struct {
		WorkerID string `json:"workerId"`
	}
	if err := json.Unmarshal([]byte(ticket.ParamsJson), &params); err != nil {
		t.Fatal(err)
	}
	return params.WorkerID
}
