package database

import (
	"context"
	"path/filepath"
	"strings"
	"testing"
)

func TestInitializeAppliesConsolidatedSchemaAndSeeds(t *testing.T) {
	ctx := context.Background()
	dbPath := filepath.Join(t.TempDir(), "webui.db")
	dsn := "file:" + dbPath + "?_journal_mode=WAL&_busy_timeout=10000&_txlock=immediate"

	db, err := Initialize(ctx, dsn)
	if err != nil {
		t.Fatalf("Initialize fresh DB: %v", err)
	}

	var tableCount int
	if err = db.WithContext(ctx).Raw("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'settings'").Scan(&tableCount).Error; err != nil {
		t.Fatalf("count settings table: %v", err)
	}
	if tableCount != 1 {
		t.Fatalf("expected settings table, got count=%d", tableCount)
	}

	type settingRow struct {
		Key   string
		Value string
	}
	var rows []settingRow
	if err = db.WithContext(ctx).Raw("SELECT key, value FROM settings ORDER BY key").Scan(&rows).Error; err != nil {
		t.Fatalf("read settings seeds: %v", err)
	}
	want := map[string]string{
		"autoUpdateExcludedContainers": "",
		"vulnerabilityScanEnabled":     "false",
		"vulnerabilityScanInterval":    "0 0 * * *",
	}
	if len(rows) != len(want) {
		t.Fatalf("unexpected settings seed rows: %+v", rows)
	}
	for _, r := range rows {
		if w, ok := want[r.Key]; !ok || r.Value != w {
			t.Fatalf("unexpected seed row %q=%q", r.Key, r.Value)
		}
	}

	// Reopen should be idempotent and preserve custom settings.
	if err = db.WithContext(ctx).Exec("INSERT INTO settings (key, value) VALUES ('dockerApiTimeout', '99')").Error; err != nil {
		t.Fatalf("insert setting: %v", err)
	}
	if err = db.Close(); err != nil {
		t.Fatalf("close DB: %v", err)
	}

	reopened, err := Initialize(ctx, dsn)
	if err != nil {
		t.Fatalf("reopen DB: %v", err)
	}
	defer func() { _ = reopened.Close() }()

	var got string
	if err = reopened.WithContext(ctx).Raw("SELECT value FROM settings WHERE key = 'dockerApiTimeout'").Scan(&got).Error; err != nil {
		t.Fatalf("read persisted setting: %v", err)
	}
	if got != "99" {
		t.Fatalf("expected persisted value 99, got %q", got)
	}
}

func TestInitializeRejectsLegacyPragmaDSN(t *testing.T) {
	dbPath := filepath.Join(t.TempDir(), "legacy.db")
	dsn := "file:" + dbPath + "?_pragma=journal_mode(WAL)&_txlock=immediate"
	if _, err := ParseSQLiteConnectionString(dsn); err == nil || !strings.Contains(err.Error(), "_pragma") {
		t.Fatalf("expected _pragma error from ParseSQLiteConnectionString, got %v", err)
	}
	if _, err := Initialize(context.Background(), dsn); err == nil || !strings.Contains(err.Error(), "_pragma") {
		t.Fatalf("expected _pragma error from Initialize, got %v", err)
	}
}
