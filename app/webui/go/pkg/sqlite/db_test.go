package sqlite

import (
	"errors"
	"fmt"
	"net/url"
	"testing"

	"github.com/go-openapi/testify/v2/require"
	sqlite3 "github.com/mattn/go-sqlite3"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

type (
	widget struct {
		ID   string `gorm:"primaryKey"`
		Name string
	}
)

var errWidgetNotFound = errors.New("widget not found")

func newTestDB(t *testing.T) *gorm.DB {
	t.Helper()
	db, err := gorm.Open(sqlite.Open(":memory:"), &gorm.Config{})
	require.NoError(t, err)
	sqlDB, err := db.DB()
	require.NoError(t, err)
	sqlDB.SetMaxOpenConns(1)
	require.NoError(t, db.AutoMigrate(&widget{}))
	return db
}

func TestFirstWhereFound(t *testing.T) {
	db := newTestDB(t)
	require.NoError(t, db.Create(&widget{ID: "w-1", Name: "alpha"}).Error)

	got, err := FirstWhere[widget](t.Context(), db, errWidgetNotFound, "name = ?", "alpha")
	require.NoError(t, err)
	require.Equal(t, "w-1", got.ID)
}

func TestFirstWhereNotFoundReturnsSentinel(t *testing.T) {
	db := newTestDB(t)

	_, err := FirstWhere[widget](t.Context(), db, errWidgetNotFound, "name = ?", "missing")
	require.ErrorIs(t, err, errWidgetNotFound)
}

func TestFirstWhereNotFoundWithNilSentinel(t *testing.T) {
	db := newTestDB(t)

	_, err := FirstWhere[widget](t.Context(), db, nil, "name = ?", "missing")
	require.Error(t, err)
	require.ErrorIs(t, err, gorm.ErrRecordNotFound)
}

func TestNormalizeQuery(t *testing.T) {
	in := url.Values{
		"_fk":           {"0"},
		"_foreign_keys": {"false"},
		"_timeout":      {"5000"},
		"_sync":         {"NORMAL"},
		"_vacuum":       {"INCREMENTAL"},
		"_cslike":       {"true"},
		"_locking":      {"NORMAL"},
		"_journal_mode": {"WAL"},
		"_cache_size":   {"-2000"},
		"_txlock":       {"immediate"},
		"_query_only":   {"1"},
		"mode":          {"rwc"},
	}
	got, err := NormalizeQuery(in)
	require.NoError(t, err)
	require.Equal(t, url.Values{
		"_auto_vacuum":         {"INCREMENTAL"},
		"_busy_timeout":        {"5000"},
		"_case_sensitive_like": {"true"},
		"_locking_mode":        {"NORMAL"},
		"_synchronous":         {"NORMAL"},
		"_journal_mode":        {"WAL"},
		"_cache_size":          {"-2000"},
		"_txlock":              {"immediate"},
		"_query_only":          {"1"},
		"mode":                 {"rwc"},
	}, got)
	require.True(t, HasParam(got, "_busy_timeout"))
	require.False(t, HasParam(got, "_foreign_keys"))
}

func TestNormalizeQueryRejectsPragma(t *testing.T) {
	_, err := NormalizeQuery(url.Values{"_pragma": {"journal_mode(WAL)"}})
	require.Error(t, err)
	require.ErrorContains(t, err, "_pragma")

	_, err = NormalizeQuery(url.Values{"_PRAGMA": {"busy_timeout(5000)"}})
	require.Error(t, err)
	require.ErrorContains(t, err, "_PRAGMA")
}

func TestIsRetryableWriteErrorSQLite3Codes(t *testing.T) {
	busyErr := sqlite3.Error{Code: sqlite3.ErrBusy}
	lockedErr := sqlite3.Error{Code: sqlite3.ErrLocked}
	uniqueErr := sqlite3.Error{Code: sqlite3.ErrConstraint, ExtendedCode: sqlite3.ErrConstraintUnique}

	require.True(t, IsRetryableWriteError(busyErr))
	require.True(t, IsRetryableWriteError(fmt.Errorf("wrapped: %w", busyErr)))
	require.True(t, IsRetryableWriteError(lockedErr))
	require.True(t, IsRetryableWriteError(fmt.Errorf("wrapped: %w", lockedErr)))
	require.False(t, IsRetryableWriteError(uniqueErr))
	require.False(t, IsRetryableWriteError(nil))
}
