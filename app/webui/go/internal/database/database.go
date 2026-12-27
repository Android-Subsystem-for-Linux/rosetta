// Package database manages the WebUI SQLite database, read pool, and schema initialization.
package database

import (
	"cmp"
	"context"
	"database/sql"
	_ "embed"
	"errors"
	"fmt"
	"log/slog"
	"net/url"
	"path/filepath"
	"slices"
	"strings"
	"time"

	sqlite3 "github.com/mattn/go-sqlite3"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"

	kit "kit.getarcane.app"
	"kit.getarcane.app/acfs"

	sqliteutil "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/sqlite"
)

//go:embed schema.sql
var consolidatedSchemaSQL string

const preparedStmtMaxSize = 256

type DB struct {
	*gorm.DB
	reader *sql.DB
}

var customGormLogger logger.Interface

func SetGormLogger(l logger.Interface) {
	customGormLogger = l
}

func Initialize(ctx context.Context, databaseURL string) (database *DB, err error) {
	if !strings.HasPrefix(databaseURL, "file:") {
		return nil, fmt.Errorf("unsupported database URL (only SQLite file: is supported): %s", databaseURL)
	}
	connString, err := ParseSQLiteConnectionString(databaseURL)
	if err != nil {
		return nil, fmt.Errorf("failed to parse SQLite connection string: %w", err)
	}
	path, err := kit.SQLitePathFromDSN(connString)
	if err != nil {
		return nil, fmt.Errorf("failed to prepare SQLite directory: %w", err)
	}
	dir := filepath.Dir(path)
	if path != "" && !strings.HasPrefix(path, ":memory:") && dir != "" && dir != "." {
		absDir, absErr := filepath.Abs(dir)
		if absErr != nil {
			return nil, fmt.Errorf("failed to prepare SQLite directory: %w", absErr)
		}
		if err = (acfs.Host{}).MkdirAll(ctx, absDir, 0o755); err != nil {
			return nil, fmt.Errorf("failed to prepare SQLite directory: %w", err)
		}
	}
	readDSN := sqliteReadDSN(connString)
	dialector := sqlite.Open(connString)

	var gormDB *gorm.DB
	connectStart := time.Now()
	for attempt := 1; ; attempt++ {
		if err = ctx.Err(); err != nil {
			return nil, fmt.Errorf("failed to connect to database: %w", err)
		}
		gormDB, err = gorm.Open(dialector, &gorm.Config{
			Logger: customGormLogger,
			NowFunc: func() time.Time {
				return time.Now().UTC()
			},
			SkipDefaultTransaction:           true,
			IgnoreRelationshipsWhenMigrating: true,
		})
		if err == nil {
			break
		}
		wait := min(time.Second<<min(attempt-1, 4), 15*time.Second)
		if time.Since(connectStart)+wait > time.Minute {
			err = fmt.Errorf("gave up after %d attempts: %w", attempt, err)
			break
		}
		slog.InfoContext(ctx, "Failed to initialize database", "attempt", attempt, "retryIn", wait, "error", err)
		select {
		case <-time.After(wait):
		case <-ctx.Done():
			return nil, fmt.Errorf("failed to connect to database: %w", ctx.Err())
		}
	}
	if err != nil {
		return nil, fmt.Errorf("failed to connect to database: %w", err)
	}
	db := &DB{DB: gormDB}
	defer func() {
		if err == nil {
			return
		}
		if closeErr := db.Close(); closeErr != nil {
			slog.WarnContext(ctx, "Failed to close database after initialization failure", "error", closeErr)
		}
	}()
	if cancellationErr := ctx.Err(); cancellationErr != nil {
		return nil, cancellationErr
	}
	sqlDB, err := db.DB.DB()
	if err != nil {
		return nil, fmt.Errorf("failed to get sql.DB: %w", err)
	}
	conns := 10
	if isInMemorySQLite(connString) {
		conns = 1
	} else if readDSN != "" {
		conns = sqliteWriteConns
	}
	sqlDB.SetMaxIdleConns(conns)
	sqlDB.SetMaxOpenConns(conns)
	sqlDB.SetConnMaxLifetime(0)
	sqlDB.SetConnMaxIdleTime(sqliteConnMaxIdleTime)

	if err = ensureSchema(ctx, sqlDB); err != nil {
		return nil, fmt.Errorf("failed to apply SQLite schema: %w", err)
	}
	if readDSN == "" {
		pool, poolErr := newStmtCachePool(ctx, sqlDB)
		if poolErr != nil {
			return nil, poolErr
		}
		gormDB.ConnPool = pool
		gormDB.Statement.ConnPool = pool
		return db, nil
	}
	if db.reader, err = attachSQLiteReadPool(ctx, gormDB, sqlDB, readDSN); err != nil {
		return nil, err
	}
	return db, nil
}

func ensureSchema(ctx context.Context, db *sql.DB) error {
	var settingsTables int
	if err := db.QueryRowContext(ctx, "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'settings'").Scan(&settingsTables); err != nil {
		return err
	}
	if settingsTables > 0 {
		return nil
	}
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	if _, err = tx.ExecContext(ctx, consolidatedSchemaSQL); err != nil {
		_ = tx.Rollback()
		return err
	}
	if err = tx.Commit(); err != nil {
		return err
	}
	slog.InfoContext(ctx, "Initialized SQLite schema from consolidated schema.sql")
	return nil
}

func ParseSQLiteConnectionString(connString string) (string, error) {
	if !strings.HasPrefix(connString, "file:") {
		connString = "file:" + connString
	}

	connStringURL, err := url.Parse(connString)
	if err != nil {
		return "", fmt.Errorf("failed to parse SQLite connection string: %w", err)
	}

	qs, err := sqliteutil.NormalizeQuery(connStringURL.Query())
	if err != nil {
		return "", fmt.Errorf("failed to parse SQLite connection string: %w", err)
	}
	qs.Set("_foreign_keys", "1")
	if !sqliteutil.HasParam(qs, "_busy_timeout") {
		qs.Set("_busy_timeout", "10000")
	}
	if !slices.Contains([]string{"ro", "memory"}, qs.Get("mode")) && !strings.HasPrefix(cmp.Or(connStringURL.Opaque, connStringURL.Path), ":memory:") {
		if !sqliteutil.HasParam(qs, "_journal_mode") {
			qs.Set("_journal_mode", "WAL")
		}
		if !sqliteutil.HasParam(qs, "_synchronous") {
			qs.Set("_synchronous", "NORMAL")
		}
		if !sqliteutil.HasParam(qs, "_cache_size") {
			qs.Set("_cache_size", "-2000")
		}
		if qs.Get("_txlock") == "" {
			qs.Set("_txlock", "immediate")
		}
	}
	return (&url.URL{
		Scheme:   connStringURL.Scheme,
		Opaque:   connStringURL.Opaque,
		User:     connStringURL.User,
		Host:     connStringURL.Host,
		Path:     connStringURL.Path,
		RawPath:  connStringURL.RawPath,
		RawQuery: qs.Encode(),
		Fragment: connStringURL.Fragment,
	}).String(), nil
}

func (db *DB) FindEnvironmentIDByAPIKey(ctx context.Context, apiKey string) (string, error) {
	var envID string
	err := db.WithContext(ctx).Table("environments").
		Select("environments.id").
		Joins("INNER JOIN api_keys ON api_keys.id = environments.api_key_id").
		Where("api_keys.key = ?", apiKey).
		Pluck("environments.id", &envID).Error
	if err != nil {
		return "", err
	}
	if envID == "" {
		return "", gorm.ErrRecordNotFound
	}
	return envID, nil
}

func isInMemorySQLite(connString string) bool {
	u, err := url.Parse(connString)
	if err != nil {
		return false
	}
	return u.Query().Get("mode") == "memory" || strings.HasPrefix(cmp.Or(u.Opaque, u.Path), ":memory:")
}

func IsDuplicateKeyError(_ *gorm.DB, err error) bool {
	return errors.Is(err, gorm.ErrDuplicatedKey) ||
		errors.Is(err, sqlite3.ErrConstraintUnique) ||
		errors.Is(err, sqlite3.ErrConstraintPrimaryKey) ||
		errors.Is(err, sqlite3.ErrConstraintRowID)
}

func IsForeignKeyError(_ *gorm.DB, err error) bool {
	return errors.Is(err, gorm.ErrForeignKeyViolated) ||
		errors.Is(err, sqlite3.ErrConstraintForeignKey)
}

func (db *DB) Close() error {
	sqlDB, err := db.DB.DB()
	if err != nil {
		return err
	}
	if db.reader == nil {
		return sqlDB.Close()
	}
	return errors.Join(db.reader.Close(), sqlDB.Close())
}
