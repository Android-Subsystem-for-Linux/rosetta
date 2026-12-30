package francis

import (
	"cmp"
	"context"
	"database/sql"
	"errors"
	"fmt"
	"log/slog"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"uuid"

	"github.com/italypaleale/francis/builtin/workflow"
	"github.com/italypaleale/francis/components"
	"github.com/italypaleale/francis/components/standalone"
	"github.com/italypaleale/francis/host/local"
	_ "github.com/mattn/go-sqlite3"

	sqliteutil "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/sqlite"
)

func StorePath(databasePath string) string {
	extension := filepath.Ext(databasePath)
	return strings.TrimSuffix(databasePath, extension) + ".francis" + cmp.Or(extension, ".db")
}

func StoreURL(databaseURL string) (string, error) {
	if !strings.HasPrefix(databaseURL, "file:") {
		return "", errors.New("actor storage requires a file-backed SQLite database URL")
	}
	parsed, err := url.Parse(databaseURL)
	if err != nil {
		return "", fmt.Errorf("parse actor database URL: %w", err)
	}
	databasePath := parsed.Path
	if parsed.Opaque != "" {
		if databasePath, err = url.PathUnescape(parsed.Opaque); err != nil {
			return "", fmt.Errorf("parse actor database URL: %w", err)
		}
	}
	if databasePath == "" || strings.HasPrefix(databasePath, ":memory:") || parsed.Query().Get("mode") == "memory" {
		return "", errors.New("actor storage requires a file-backed SQLite database")
	}
	query, err := sqliteutil.NormalizeQuery(parsed.Query())
	if err != nil {
		return "", fmt.Errorf("normalize actor database URL: %w", err)
	}
	query.Del("mode")
	query.Set("_foreign_keys", "1")
	if !sqliteutil.HasParam(query, "_txlock") {
		query.Set("_txlock", "immediate")
	}
	if !sqliteutil.HasParam(query, "_busy_timeout") {
		query.Set("_busy_timeout", "10000")
	}
	if !sqliteutil.HasParam(query, "_synchronous") {
		query.Set("_synchronous", "NORMAL")
	}
	if !sqliteutil.HasParam(query, "_journal_mode") {
		query.Set("_journal_mode", "WAL")
	}
	return "file:" + (&url.URL{Path: StorePath(databasePath)}).EscapedPath() + "?" + query.Encode(), nil
}

type closingActorProvider struct {
	components.ActorProvider
	db *sql.DB
}

func (p *closingActorProvider) Close() error {
	return errors.Join(p.ActorProvider.Close(), p.db.Close())
}

func openStoreDB(storeURL string) (*sql.DB, error) {
	parsed, err := url.Parse(storeURL)
	if err != nil {
		return nil, fmt.Errorf("parse actor store URL: %w", err)
	}
	storePath := parsed.Path
	if parsed.Opaque != "" {
		if storePath, err = url.PathUnescape(parsed.Opaque); err != nil {
			return nil, fmt.Errorf("parse actor store URL: %w", err)
		}
	}
	dir := filepath.Dir(storePath)
	if storePath != "" && dir != "" && dir != "." {
		if err = os.MkdirAll(dir, 0o755); err != nil {
			return nil, fmt.Errorf("create actor database directory: %w", err)
		}
	}
	db, err := sql.Open("sqlite3", storeURL)
	if err != nil {
		return nil, fmt.Errorf("open actor SQLite database: %w", err)
	}
	return db, nil
}

func providerOption(db *sql.DB) local.HostOption {
	return local.WithStandaloneSQLiteProvider(standalone.StandaloneSQLiteOptions{DB: db, TablePrefix: TablePrefix})
}

func openProvider(ctx context.Context, storeURL string) (components.ActorProvider, error) {
	db, err := openStoreDB(storeURL)
	if err != nil {
		return nil, err
	}
	cfg := components.NewProviderConfig()
	cfg.HostHealthCheckDeadline = hostHealthCheckDeadline
	cfg.MaxHosts = 1
	provider, err := standalone.NewStandaloneSQLiteBacked(slog.Default(), standalone.StandaloneSQLiteOptions{DB: db, TablePrefix: TablePrefix}, cfg)
	if err != nil {
		return nil, errors.Join(err, db.Close())
	}
	wrapped := &closingActorProvider{ActorProvider: provider, db: db}
	if err = wrapped.Init(ctx); err != nil {
		return nil, errors.Join(fmt.Errorf("initialize actor provider: %w", err), wrapped.Close())
	}
	return wrapped, nil
}

func prepareStore(ctx context.Context, storeURL, address string, workflows []*workflow.Workflow) (err error) {
	provider, err := openProvider(ctx, storeURL)
	if err != nil {
		return fmt.Errorf("open actor storage: %w", err)
	}
	defer func() {
		if closeErr := provider.Close(); closeErr != nil {
			err = errors.Join(err, fmt.Errorf("close actor provider: %w", closeErr))
		}
	}()
	var errs []error
	if clearErr := clearStaleLocalHosts(ctx, provider, address); clearErr != nil {
		errs = append(errs, clearErr)
	}
	if len(workflows) > 0 {
		if cancelErr := removeOrphanedCancelsWithProvider(ctx, provider, workflows); cancelErr != nil {
			errs = append(errs, cancelErr)
		}
	}
	return errors.Join(errs...)
}

func clearStaleLocalHosts(ctx context.Context, provider components.ActorProvider, address string) error {
	hosts, err := provider.ListHosts(ctx)
	if err != nil {
		return fmt.Errorf("list local actor hosts: %w", err)
	}
	for _, host := range hosts {
		if host.Address != address {
			continue
		}
		unregisterErr := provider.UnregisterHost(ctx, host.HostID, components.UnregisterHostOpts{})
		if unregisterErr != nil && !errors.Is(unregisterErr, components.ErrHostUnregistered) {
			return fmt.Errorf("clear stale local actor host %s: %w", host.HostID, unregisterErr)
		}
		slog.InfoContext(ctx, "Cleared stale local actor host registration", "hostId", host.HostID, "address", host.Address)
	}
	return nil
}

func removeOrphanedCancelsWithProvider(ctx context.Context, provider components.ActorProvider, workflows []*workflow.Workflow) error {
	for _, wf := range workflows {
		actorType := workflow.ActorTypePrefix + wf.Name()
		cancels, listErr := unfinishedCancels(ctx, provider, actorType)
		if listErr != nil {
			return listErr
		}
		if len(cancels) == 0 {
			continue
		}
		started, listErr := startedInstances(ctx, provider, actorType)
		if listErr != nil {
			return listErr
		}
		for _, job := range cancels {
			if _, ok := started[job.ActorID]; ok {
				continue
			}
			deleteErr := provider.DeleteJob(ctx, actorType, job.ActorID, job.JobID, components.DeleteJobReq{})
			if deleteErr != nil && !errors.Is(deleteErr, components.ErrNoJob) {
				return fmt.Errorf("remove orphaned %s cancel job: %w", wf.Name(), deleteErr)
			}
			slog.InfoContext(ctx, "Removed orphaned workflow cancel job", "workflow", wf.Name(), "instanceId", job.ActorID, "jobId", job.JobID)
		}
	}
	return nil
}

func unfinishedCancels(ctx context.Context, provider components.ActorProvider, actorType string) ([]components.JobInfo, error) {
	var cancels []components.JobInfo
	var after components.UUIDCursor
	for {
		page, err := provider.QueryJobs(ctx, components.QueryJobsReq{
			ActorType: actorType,
			After:     after,
			Limit:     components.MaxManagementListLimit,
		})
		if err != nil {
			return nil, fmt.Errorf("list %s jobs: %w", actorType, err)
		}
		for _, job := range page.Jobs {
			if job.Method == "cancel" && job.Status != components.JobStatusCompleted {
				cancels = append(cancels, job)
			}
		}
		if !page.HasMore || len(page.Jobs) == 0 {
			return cancels, nil
		}
		if after, err = uuid.Parse(page.Jobs[len(page.Jobs)-1].JobID); err != nil {
			return nil, fmt.Errorf("page %s jobs: %w", actorType, err)
		}
	}
}

func startedInstances(ctx context.Context, provider components.ActorProvider, actorType string) (map[string]struct{}, error) {
	started := map[string]struct{}{}
	after := ""
	for {
		page, err := provider.ListStates(ctx, components.ListStatesReq{
			ActorType: actorType,
			After:     after,
			Limit:     components.MaxListStatesLimit,
		})
		if err != nil {
			return nil, fmt.Errorf("list %s instances: %w", actorType, err)
		}
		for _, state := range page.States {
			started[state.ActorID] = struct{}{}
		}
		if !page.HasMore || len(page.States) == 0 {
			return started, nil
		}
		after = page.States[len(page.States)-1].ActorID
	}
}

func ClearRestoredHosts(ctx context.Context, databaseURL string) (err error) {
	storeURL, err := StoreURL(databaseURL)
	if err != nil {
		return err
	}
	provider, err := openProvider(ctx, storeURL)
	if err != nil {
		return fmt.Errorf("open restored actor storage: %w", err)
	}
	defer func() {
		if closeErr := provider.Close(); closeErr != nil {
			err = errors.Join(err, fmt.Errorf("close restored actor provider: %w", closeErr))
		}
	}()
	hosts, err := provider.ListHosts(ctx)
	if err != nil {
		return fmt.Errorf("list restored actor hosts: %w", err)
	}
	for _, host := range hosts {
		err = provider.UnregisterHost(ctx, host.HostID, components.UnregisterHostOpts{})
		if err != nil && !errors.Is(err, components.ErrHostUnregistered) {
			return fmt.Errorf("remove restored actor host: %w", err)
		}
	}
	return nil
}
