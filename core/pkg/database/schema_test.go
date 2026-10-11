package database

import (
	"context"
	"database/sql"
	"path/filepath"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	_ "modernc.org/sqlite"
)

func TestApplyCreatesSharedTablesIdempotently(t *testing.T) {
	db, err := sql.Open("sqlite", "file:"+filepath.Join(t.TempDir(), "rosetta.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = db.Close() }()
	for range 2 {
		if err := Apply(context.Background(), db, assets.New()); err != nil {
			t.Fatal(err)
		}
	}
	want := map[string]string{
		"native_cache_objects":            "table",
		"native_cache_objects_lru":        "index",
		"native_cache_objects_global_lru": "index",
		"file_inodes":                     "table",
		"file_xattrs":                     "table",
	}
	rows, err := db.Query("SELECT name, type FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = rows.Close() }()
	got := map[string]string{}
	for rows.Next() {
		var name, kind string
		if err := rows.Scan(&name, &kind); err != nil {
			t.Fatal(err)
		}
		got[name] = kind
	}
	if len(got) != len(want) {
		t.Fatalf("schema objects: %v", got)
	}
	for name, kind := range want {
		if got[name] != kind {
			t.Fatalf("schema object %s: got %q want %q", name, got[name], kind)
		}
	}
}

func TestStatementsSkipCommentsAndBlankParts(t *testing.T) {
	got := statements("-- head; with semicolon\nCREATE TABLE a (x);\n\n  -- note\nCREATE INDEX b ON a (x);\n")
	if len(got) != 2 || got[0] != "CREATE TABLE a (x)" || got[1] != "CREATE INDEX b ON a (x)" {
		t.Fatalf("statements: %q", got)
	}
}
