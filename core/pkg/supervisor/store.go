// Package supervisor 是 rosetta 的唯一编排者与 worker 管理者。
// 进程内只此一个实例(SupervisorService 所在的 :supervisor 进程);
// 一切持久真值落在 <dataDir>/databases/rosetta.db(WAL),供故障恢复。
// 设计公理:Go 只做决策与台账;全部 binder/framework 操作由 Kotlin
// 辅助层驱动——对象流永远不过 Go/句柄,Go 只收/回原始类型。
package supervisor

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"path/filepath"

	_ "modernc.org/sqlite"
)

var (
	ErrExists   = errors.New("supervisor: 容器已存在")
	ErrNotFound = errors.New("supervisor: 对象不存在")
	ErrConflict = errors.New("supervisor: 状态冲突")
	ErrSlotFull = errors.New("supervisor: worker 槽位已满")
)

// 容器状态(与 workers/.../parcel/ContainerInfo 的常量一致)。
const (
	ContainerCreating = 0
	ContainerCreated  = 1
	ContainerRunning  = 2
	ContainerPaused   = 3
	ContainerStopped  = 4
)

// worker 状态(与 parcel/WorkerInfo 一致)。
const (
	WorkerStarting = 0
	WorkerReady    = 1
	WorkerDead     = 2
)

const (
	RoleSentry   = "sentry"
	RoleGofer    = "gofer"
	RoleExecutor = "executor"
)

// SlotCount 是 KSP 生成的 worker 进程类数量,即槽位上限。
const SlotCount = 512

type Worker struct {
	ID            string
	Slot          int
	Role          string
	ContainerID   string
	PID           int
	State         int
	RequestID     string
	NativeThreads int
}

type ContainerRow struct {
	ID         string
	SpecJSON   string
	Status     int
	ExitCode   int32
	SentryWork string
}

type store struct{ db *sql.DB }

// openStore 打开(并按需建表)共享库。xattr_overlay 表由 gofer 进程内
// 的 xattr provider 在同一路径上自行建表;两族表互不触碰。
func openStore(dataDir string) (*store, error) {
	if dataDir == "" {
		return nil, fmt.Errorf("supervisor: 缺少 app 私有目录")
	}
	dir := filepath.Join(dataDir, "databases")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	path := filepath.Join(dir, "rosetta.db")
	dsn := "file:" + path + "?_pragma=journal_mode(WAL)&_pragma=busy_timeout(5000)&_pragma=synchronous(NORMAL)"
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	statements := []string{
		`CREATE TABLE IF NOT EXISTS workers (
			worker_id TEXT PRIMARY KEY,
			slot INTEGER NOT NULL,
			role TEXT NOT NULL,
			container_id TEXT NOT NULL DEFAULT '',
			pid INTEGER NOT NULL DEFAULT 0,
			state INTEGER NOT NULL DEFAULT 0,
			request_id TEXT NOT NULL DEFAULT '',
			native_threads INTEGER NOT NULL DEFAULT 0)`,
		`CREATE UNIQUE INDEX IF NOT EXISTS one_live_slot
			ON workers(slot) WHERE state <> 2`,
		`CREATE TABLE IF NOT EXISTS containers (
			id TEXT PRIMARY KEY,
			spec_json TEXT NOT NULL,
			status INTEGER NOT NULL DEFAULT 0,
			exit_code INTEGER NOT NULL DEFAULT 0,
			sentry_worker_id TEXT NOT NULL DEFAULT '')`,
		`CREATE TABLE IF NOT EXISTS meta (
			key TEXT PRIMARY KEY,
			value TEXT NOT NULL)`,
	}
	for _, statement := range statements {
		if _, err := db.Exec(statement); err != nil {
			_ = db.Close()
			return nil, fmt.Errorf("supervisor: 初始化数据库: %w", err)
		}
	}
	_ = os.Chmod(path, 0o600)
	return &store{db: db}, nil
}

func (s *store) Close() error { return s.db.Close() }

// allocateSlot 取最小空闲槽并把槽号写回 w.Slot;
// slot 复用要求调用方先处死台账上的旧 pid。
func (s *store) allocateSlot(ctx context.Context, w *Worker) error {
	if w.ID == "" || w.Role == "" {
		return fmt.Errorf("supervisor: worker 身份非法")
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	// 逐号探测(512 以内的单点查询远快于一次进程启动)。
	slot := 0
	for {
		var used int
		if err := tx.QueryRowContext(ctx,
			`SELECT COUNT(1) FROM workers WHERE slot = ? AND state <> 2`, slot).Scan(&used); err != nil {
			return err
		}
		if used == 0 {
			break
		}
		slot++
		if slot >= SlotCount {
			return ErrSlotFull
		}
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO workers
		(worker_id, slot, role, container_id, pid, state, request_id, native_threads)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
		w.ID, slot, w.Role, w.ContainerID, w.PID, w.State, w.RequestID, w.NativeThreads); err != nil {
		return err
	}
	w.Slot = slot
	return tx.Commit()
}

func (s *store) worker(ctx context.Context, workerID string) (*Worker, error) {
	var w Worker
	err := s.db.QueryRowContext(ctx, `SELECT worker_id, slot, role, container_id, pid, state, request_id, native_threads
		FROM workers WHERE worker_id = ?`, workerID).
		Scan(&w.ID, &w.Slot, &w.Role, &w.ContainerID, &w.PID, &w.State, &w.RequestID, &w.NativeThreads)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	return &w, err
}

func (s *store) workers(ctx context.Context) ([]Worker, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT worker_id, slot, role, container_id, pid, state, request_id, native_threads
		FROM workers ORDER BY slot`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []Worker
	for rows.Next() {
		var w Worker
		if err := rows.Scan(&w.ID, &w.Slot, &w.Role, &w.ContainerID, &w.PID, &w.State, &w.RequestID, &w.NativeThreads); err != nil {
			return nil, err
		}
		out = append(out, w)
	}
	return out, rows.Err()
}

func (s *store) markWorker(ctx context.Context, workerID string, state, pid int) error {
	result, err := s.db.ExecContext(ctx, `UPDATE workers SET state = ?, pid = ? WHERE worker_id = ?`,
		state, pid, workerID)
	if err != nil {
		return err
	}
	if n, err := result.RowsAffected(); err != nil || n == 0 {
		return ErrNotFound
	}
	return nil
}

// setWorkerPid 只落 pid(attach 握手回报;state 由认养/死亡路径管)。
func (s *store) setWorkerPid(ctx context.Context, workerID string, pid int) error {
	result, err := s.db.ExecContext(ctx, `UPDATE workers SET pid = ? WHERE worker_id = ?`,
		pid, workerID)
	if err != nil {
		return err
	}
	if n, err := result.RowsAffected(); err != nil || n == 0 {
		return ErrNotFound
	}
	return nil
}

// pidOfSlot 取该槽当前存活行(state<>2)的 pid;killSlot 语义。
func (s *store) pidOfSlot(ctx context.Context, slot int) (int, error) {
	var pid int
	err := s.db.QueryRowContext(ctx,
		`SELECT pid FROM workers WHERE slot = ? AND state <> 2`, slot).Scan(&pid)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	return pid, err
}

// pidOfSlotOthers 取该槽上其他 worker 行最近一次的 pid;slot 复用前的
// 陈旧进程清理语义(新行已插入、自身排除)。
func (s *store) pidOfSlotOthers(ctx context.Context, slot int, excludeWorkerID string) (int, error) {
	var pid int
	err := s.db.QueryRowContext(ctx,
		`SELECT pid FROM workers WHERE slot = ? AND worker_id <> ? AND pid > 0
			ORDER BY rowid DESC LIMIT 1`, slot, excludeWorkerID).Scan(&pid)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	return pid, err
}

func (s *store) pidOfWorker(ctx context.Context, workerID string) (int, error) {
	var pid int
	err := s.db.QueryRowContext(ctx,
		`SELECT pid FROM workers WHERE worker_id = ?`, workerID).Scan(&pid)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	return pid, err
}

// metaGet/metaSet 是跨进程生命周期的小键值面(容量锚等)。
func (s *store) metaGet(ctx context.Context, key string) (string, error) {
	var value string
	err := s.db.QueryRowContext(ctx, `SELECT value FROM meta WHERE key = ?`, key).Scan(&value)
	if errors.Is(err, sql.ErrNoRows) {
		return "", nil
	}
	return value, err
}

func (s *store) metaSet(ctx context.Context, key, value string) error {
	_, err := s.db.ExecContext(ctx, `INSERT INTO meta(key, value) VALUES(?, ?)
		ON CONFLICT(key) DO UPDATE SET value = excluded.value`, key, value)
	return err
}

// createContainer 登记容器;ID 由客户端选定(OCI/runsc 语义)。
func (s *store) createContainer(ctx context.Context, row ContainerRow) error {
	if row.ID == "" || row.SpecJSON == "" {
		return fmt.Errorf("supervisor: 容器 ID 或 OCI 配置为空")
	}
	result, err := s.db.ExecContext(ctx, `INSERT INTO containers(id, spec_json, status, sentry_worker_id)
		VALUES (?, ?, ?, ?) ON CONFLICT(id) DO NOTHING`,
		row.ID, row.SpecJSON, ContainerCreating, row.SentryWork)
	if err != nil {
		return err
	}
	if n, err := result.RowsAffected(); err != nil || n == 0 {
		return ErrExists
	}
	return nil
}

func (s *store) container(ctx context.Context, id string) (*ContainerRow, error) {
	var c ContainerRow
	err := s.db.QueryRowContext(ctx, `SELECT id, spec_json, status, exit_code, sentry_worker_id
		FROM containers WHERE id = ?`, id).
		Scan(&c.ID, &c.SpecJSON, &c.Status, &c.ExitCode, &c.SentryWork)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	return &c, err
}

func (s *store) containers(ctx context.Context) ([]ContainerRow, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT id, spec_json, status, exit_code, sentry_worker_id
		FROM containers ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []ContainerRow
	for rows.Next() {
		var c ContainerRow
		if err := rows.Scan(&c.ID, &c.SpecJSON, &c.Status, &c.ExitCode, &c.SentryWork); err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

// setContainerState 只允许合法的单向迁移;stopped 时记退出码。
func (s *store) setContainerState(ctx context.Context, id string, expected []int, next int, exitCode int32) error {
	if len(expected) == 0 {
		return fmt.Errorf("supervisor: 缺状态迁移前提")
	}
	query := `UPDATE containers SET status = ?,
		exit_code = CASE WHEN ? = 4 THEN ? ELSE exit_code END WHERE id = ? AND status IN (`
	args := []any{next, next, exitCode, id}
	for i, e := range expected {
		if i > 0 {
			query += ","
		}
		query += "?"
		args = append(args, e)
	}
	query += ")"
	result, err := s.db.ExecContext(ctx, query, args...)
	if err != nil {
		return err
	}
	if n, err := result.RowsAffected(); err != nil || n == 0 {
		return ErrConflict
	}
	return nil
}

func (s *store) bindSentry(ctx context.Context, id, workerID string) error {
	_, err := s.db.ExecContext(ctx, `UPDATE containers SET sentry_worker_id = ? WHERE id = ?`, workerID, id)
	return err
}

// forceContainerState 无条件写入状态(仅恢复重建路径使用:
// 以存活 sentry 回报的 state() 为真相覆盖台账)。
func (s *store) forceContainerState(ctx context.Context, id string, status int, exitCode int32) error {
	result, err := s.db.ExecContext(ctx, `UPDATE containers SET status = ?,
		exit_code = CASE WHEN ? = 4 THEN ? ELSE exit_code END WHERE id = ?`,
		status, status, exitCode, id)
	if err != nil {
		return err
	}
	if n, err := result.RowsAffected(); err != nil || n == 0 {
		return ErrNotFound
	}
	return nil
}

// pidOwnedByLiveWorker 报告该 pid 当前是否由某个存活 worker 行持有
// (pid 复用防护的第二层:/proc 校名只能认出"是本包",认不出"是本包
// 另一世代的 worker"——并发容器高频轮换时 OS 会复用 pid)。
func (s *store) pidOwnedByLiveWorker(ctx context.Context, pid int) (bool, error) {
	var n int
	err := s.db.QueryRowContext(ctx,
		`SELECT COUNT(1) FROM workers WHERE pid = ? AND state <> 2`, pid).Scan(&n)
	return n > 0, err
}

func (s *store) deleteContainer(ctx context.Context, id string) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM containers WHERE id = ?`, id)
	return err
}
