// Package cluster 保存跨 Android Service 进程的成员与容器真值。
package cluster

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"path/filepath"

	registrypb "github.com/LukeXeon/rosetta/core/api/rosetta/registry/v1"
	_ "modernc.org/sqlite"
)

var (
	ErrStaleTerm = errors.New("cluster: 编排任期已过期")
	ErrExists    = errors.New("cluster: 容器已存在")
	ErrNotFound  = errors.New("cluster: 容器不存在")
	ErrRetire    = errors.New("cluster: worker 与现存容器绑定冲突")
)

type Member struct {
	ID               string
	Generation       uint64
	JoinedTerm       uint64
	Kind             registrypb.MemberKind
	ContainerID      string
	HostPID          int32
	RegistryEndpoint string
	WorkerEndpoint   string
}

type Container struct {
	ID       string
	SpecJSON string
	Status   string
	ExitCode int32
	WorkerID string
	HostPID  int32
}

type Store struct{ db *sql.DB }

func Open(dataDir string) (*Store, error) {
	if dataDir == "" {
		return nil, fmt.Errorf("cluster: 缺少 app 私有目录")
	}
	root := filepath.Join(dataDir, "rosetta")
	if err := os.MkdirAll(root, 0o700); err != nil {
		return nil, err
	}
	path := filepath.Join(root, "cluster.db")
	dsn := "file:" + path + "?_pragma=journal_mode(WAL)&_pragma=busy_timeout(5000)&_pragma=synchronous(NORMAL)"
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, err
	}
	db.SetMaxOpenConns(1)
	statements := []string{
		`CREATE TABLE IF NOT EXISTS meta (
			id INTEGER PRIMARY KEY CHECK (id = 1),
			term INTEGER NOT NULL,
			revision INTEGER NOT NULL)`,
		`INSERT OR IGNORE INTO meta(id, term, revision) VALUES (1, 0, 0)`,
		`CREATE TABLE IF NOT EXISTS members (
			member_id TEXT PRIMARY KEY,
			generation INTEGER NOT NULL,
			joined_term INTEGER NOT NULL,
			kind INTEGER NOT NULL,
			container_id TEXT NOT NULL DEFAULT '',
			host_pid INTEGER NOT NULL DEFAULT 0,
			registry_endpoint TEXT NOT NULL,
			worker_endpoint TEXT NOT NULL DEFAULT '')`,
		`CREATE UNIQUE INDEX IF NOT EXISTS one_worker_per_container
			ON members(container_id)
			WHERE kind = 2 AND container_id <> ''`,
		`CREATE TABLE IF NOT EXISTS containers (
			id TEXT PRIMARY KEY,
			spec_json TEXT NOT NULL,
			status TEXT NOT NULL,
			exit_code INTEGER NOT NULL DEFAULT 0,
			worker_id TEXT NOT NULL DEFAULT '',
			host_pid INTEGER NOT NULL DEFAULT 0)`,
	}
	for _, statement := range statements {
		if _, err := db.Exec(statement); err != nil {
			_ = db.Close()
			return nil, fmt.Errorf("cluster: 初始化数据库: %w", err)
		}
	}
	_ = os.Chmod(path, 0o600)
	return &Store{db: db}, nil
}

func (s *Store) Close() error { return s.db.Close() }

// BeginTerm 只由已持有锚文件 flock 的编排者调用。
func (s *Store) BeginTerm(ctx context.Context) (uint64, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `UPDATE meta SET term = term + 1, revision = revision + 1 WHERE id = 1`); err != nil {
		return 0, err
	}
	var term uint64
	if err := tx.QueryRowContext(ctx, `SELECT term FROM meta WHERE id = 1`).Scan(&term); err != nil {
		return 0, err
	}
	if err := tx.Commit(); err != nil {
		return 0, err
	}
	return term, nil
}

func (s *Store) Term(ctx context.Context) (uint64, error) {
	var term uint64
	err := s.db.QueryRowContext(ctx, `SELECT term FROM meta WHERE id = 1`).Scan(&term)
	return term, err
}

func (s *Store) Revision(ctx context.Context) (uint64, error) {
	var revision uint64
	err := s.db.QueryRowContext(ctx, `SELECT revision FROM meta WHERE id = 1`).Scan(&revision)
	return revision, err
}

func (s *Store) write(ctx context.Context, term uint64, fn func(*sql.Tx) error) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var current uint64
	if err := tx.QueryRowContext(ctx, `SELECT term FROM meta WHERE id = 1`).Scan(&current); err != nil {
		return err
	}
	if current != term || term == 0 {
		return ErrStaleTerm
	}
	if err := fn(tx); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE meta SET revision = revision + 1 WHERE id = 1 AND term = ?`, term); err != nil {
		return err
	}
	return tx.Commit()
}

func validStatus(status string) bool {
	switch status {
	case "creating", "created", "running", "paused", "stopped":
		return true
	default:
		return false
	}
}

func (s *Store) Create(ctx context.Context, term uint64, container Container) error {
	if container.ID == "" || container.SpecJSON == "" {
		return fmt.Errorf("cluster: 容器 ID 或 OCI 配置为空")
	}
	return s.write(ctx, term, func(tx *sql.Tx) error {
		result, err := tx.ExecContext(ctx, `INSERT INTO containers(id, spec_json, status)
			VALUES (?, ?, 'creating') ON CONFLICT(id) DO NOTHING`,
			container.ID, container.SpecJSON)
		if err != nil {
			return err
		}
		if n, err := result.RowsAffected(); err != nil || n == 0 {
			return ErrExists
		}
		return nil
	})
}

// Join 为一次成员流分配代际；旧流的迟到状态与 EOF 不能影响新代际。
func (s *Store) Join(ctx context.Context, term uint64, m Member, state string, exitCode int32) (uint64, error) {
	if m.ID == "" || m.RegistryEndpoint == "" ||
		(m.Kind != registrypb.MemberKind_MEMBER_KIND_GATEWAY && m.Kind != registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER) {
		return 0, fmt.Errorf("cluster: 成员身份非法")
	}
	if m.Kind == registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER &&
		(m.ContainerID == "" || m.WorkerEndpoint == "") {
		return 0, fmt.Errorf("cluster: sentry worker 缺容器或执行端点")
	}
	if state != "" && !validStatus(state) {
		return 0, fmt.Errorf("cluster: OCI 状态非法")
	}
	var generation uint64
	err := s.write(ctx, term, func(tx *sql.Tx) error {
		var previous uint64
		var oldKind registrypb.MemberKind
		var oldContainer string
		err := tx.QueryRowContext(ctx, `SELECT generation, kind, container_id FROM members WHERE member_id = ?`, m.ID).
			Scan(&previous, &oldKind, &oldContainer)
		if err != nil && !errors.Is(err, sql.ErrNoRows) {
			return err
		}
		if err == nil && (oldKind != m.Kind || oldContainer != m.ContainerID) {
			return ErrRetire
		}
		generation = previous + 1
		if m.Kind == registrypb.MemberKind_MEMBER_KIND_SENTRY_WORKER {
			var bound, status string
			err := tx.QueryRowContext(ctx, `SELECT worker_id, status FROM containers WHERE id = ?`, m.ContainerID).
				Scan(&bound, &status)
			if errors.Is(err, sql.ErrNoRows) {
				return ErrRetire
			}
			if err != nil {
				return err
			}
			if bound != "" && bound != m.ID {
				return ErrRetire
			}
			if status == "stopped" && state != "stopped" {
				return ErrRetire
			}
			if _, err := tx.ExecContext(ctx, `UPDATE containers SET worker_id = ?, host_pid = ? WHERE id = ?`,
				m.ID, m.HostPID, m.ContainerID); err != nil {
				return err
			}
			if state != "" && state != "creating" {
				if err := updateState(ctx, tx, m.ContainerID, state, exitCode); err != nil {
					return err
				}
			}
		}
		_, err = tx.ExecContext(ctx, `INSERT INTO members
			(member_id, generation, joined_term, kind, container_id, host_pid, registry_endpoint, worker_endpoint)
			VALUES (?, ?, ?, ?, ?, ?, ?, ?)
			ON CONFLICT(member_id) DO UPDATE SET
			generation=excluded.generation, joined_term=excluded.joined_term, kind=excluded.kind,
			container_id=excluded.container_id, host_pid=excluded.host_pid,
			registry_endpoint=excluded.registry_endpoint, worker_endpoint=excluded.worker_endpoint`,
			m.ID, generation, term, m.Kind, m.ContainerID, m.HostPID, m.RegistryEndpoint, m.WorkerEndpoint)
		return err
	})
	return generation, err
}

func updateState(ctx context.Context, tx *sql.Tx, id, status string, exitCode int32) error {
	if !validStatus(status) {
		return fmt.Errorf("cluster: OCI 状态非法")
	}
	result, err := tx.ExecContext(ctx, `UPDATE containers SET status = ?,
		exit_code = CASE WHEN ? = 'stopped' THEN ? ELSE exit_code END WHERE id = ?`,
		status, status, exitCode, id)
	if err != nil {
		return err
	}
	if n, err := result.RowsAffected(); err != nil || n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) MemberState(ctx context.Context, term uint64, id string, generation uint64, status string, exitCode int32) error {
	return s.write(ctx, term, func(tx *sql.Tx) error {
		var containerID string
		err := tx.QueryRowContext(ctx, `SELECT container_id FROM members WHERE member_id = ? AND generation = ?`,
			id, generation).Scan(&containerID)
		if errors.Is(err, sql.ErrNoRows) {
			return ErrStaleTerm
		}
		if err != nil {
			return err
		}
		if containerID == "" {
			return fmt.Errorf("cluster: gateway 不能上报容器状态")
		}
		return updateState(ctx, tx, containerID, status, exitCode)
	})
}

func (s *Store) MemberDown(ctx context.Context, term uint64, id string, generation uint64, unexpected bool) error {
	return s.write(ctx, term, func(tx *sql.Tx) error {
		var containerID string
		err := tx.QueryRowContext(ctx, `SELECT container_id FROM members WHERE member_id = ? AND generation = ?`,
			id, generation).Scan(&containerID)
		if errors.Is(err, sql.ErrNoRows) {
			return nil
		}
		if err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, `DELETE FROM members WHERE member_id = ? AND generation = ?`, id, generation); err != nil {
			return err
		}
		if unexpected && containerID != "" {
			_, err := tx.ExecContext(ctx, `UPDATE containers SET status = 'stopped', exit_code = 137
				WHERE id = ? AND status NOT IN ('creating', 'stopped')`, containerID)
			return err
		}
		return nil
	})
}

// MarkWorkerDead 只在核实进程端点不可达且没有新成员流后调用。
func (s *Store) MarkWorkerDead(ctx context.Context, term uint64, workerID, containerID string) error {
	if workerID == "" || containerID == "" {
		return fmt.Errorf("cluster: 死亡核验缺身份")
	}
	return s.write(ctx, term, func(tx *sql.Tx) error {
		_, err := tx.ExecContext(ctx, `UPDATE containers SET status = 'stopped', exit_code = 137
			WHERE id = ? AND worker_id = ? AND status NOT IN ('creating', 'stopped')
			AND NOT EXISTS (SELECT 1 FROM members WHERE member_id = ?)`,
			containerID, workerID, workerID)
		return err
	})
}

func (s *Store) SetContainerState(ctx context.Context, term uint64, id, expected, next string, exitCode int32) error {
	if !validStatus(next) {
		return fmt.Errorf("cluster: OCI 状态非法")
	}
	return s.write(ctx, term, func(tx *sql.Tx) error {
		result, err := tx.ExecContext(ctx, `UPDATE containers SET status = ?,
			exit_code = CASE WHEN ? = 'stopped' THEN ? ELSE exit_code END
			WHERE id = ? AND status = ?`, next, next, exitCode, id, expected)
		if err != nil {
			return err
		}
		if n, err := result.RowsAffected(); err != nil || n == 0 {
			return fmt.Errorf("cluster: 容器状态冲突")
		}
		return nil
	})
}

func (s *Store) Delete(ctx context.Context, term uint64, id string) error {
	return s.write(ctx, term, func(tx *sql.Tx) error {
		_, err := tx.ExecContext(ctx, `DELETE FROM containers WHERE id = ?`, id)
		return err
	})
}

func (s *Store) Member(ctx context.Context, id string) (*Member, error) {
	var m Member
	err := s.db.QueryRowContext(ctx, `SELECT member_id, generation, joined_term, kind, container_id, host_pid,
		registry_endpoint, worker_endpoint FROM members WHERE member_id = ?`, id).
		Scan(&m.ID, &m.Generation, &m.JoinedTerm, &m.Kind, &m.ContainerID, &m.HostPID, &m.RegistryEndpoint, &m.WorkerEndpoint)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	return &m, err
}

func (s *Store) Members(ctx context.Context) ([]Member, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT member_id, generation, joined_term, kind, container_id, host_pid,
		registry_endpoint, worker_endpoint FROM members ORDER BY member_id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []Member
	for rows.Next() {
		var m Member
		if err := rows.Scan(&m.ID, &m.Generation, &m.JoinedTerm, &m.Kind, &m.ContainerID, &m.HostPID,
			&m.RegistryEndpoint, &m.WorkerEndpoint); err != nil {
			return nil, err
		}
		out = append(out, m)
	}
	return out, rows.Err()
}

func (s *Store) Container(ctx context.Context, id string) (*Container, error) {
	var c Container
	err := s.db.QueryRowContext(ctx, `SELECT id, spec_json, status, exit_code, worker_id, host_pid
		FROM containers WHERE id = ?`, id).
		Scan(&c.ID, &c.SpecJSON, &c.Status, &c.ExitCode, &c.WorkerID, &c.HostPID)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	return &c, err
}

func (s *Store) Containers(ctx context.Context) ([]Container, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT id, spec_json, status, exit_code, worker_id, host_pid
		FROM containers ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []Container
	for rows.Next() {
		var c Container
		if err := rows.Scan(&c.ID, &c.SpecJSON, &c.Status, &c.ExitCode, &c.WorkerID, &c.HostPID); err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}
