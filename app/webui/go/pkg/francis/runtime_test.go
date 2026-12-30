package francis

import (
	"bytes"
	"context"
	"log/slog"
	"net"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/go-openapi/testify/v2/require"
	"github.com/italypaleale/francis/actor"
	"github.com/italypaleale/francis/components"
)

func TestSQLiteHostRestartPersistence(t *testing.T) {
	databaseURL := "file:" + filepath.ToSlash(filepath.Join(t.TempDir(), "actors.db"))
	testRestartPersistence(t, databaseURL)

	var output bytes.Buffer
	runtime := &Runtime{}
	logger := slog.New(&actorLogHandler{
		Handler: slog.NewTextHandler(&output, nil),
		names:   &runtime.actorNames,
	})
	bound := logger.With("id", "job-executor/durable-hash/run-1").WithGroup("alarm")
	runtime.NameActor("durable-hash", "image-polling@0")
	bound.WarnContext(t.Context(), "Lease was lost", "actorRef", "job-coordinator/durable-hash")
	require.Contains(t, output.String(), "id=job-executor/image-polling@0/run-1")
	require.Contains(t, output.String(), "alarm.actorRef=job-coordinator/image-polling@0")
	output.Reset()
	logger.InfoContext(t.Context(), "unknown", "id", "other/unknown/run-1", "hostId", "durable-hash", slog.Group("nested", "actorRef", "job-health-executor/durable-hash"))
	require.Contains(t, output.String(), "id=other/unknown/run-1")
	require.Contains(t, output.String(), "hostId=durable-hash")
	require.Contains(t, output.String(), "nested.actorRef=job-health-executor/image-polling@0")
}

func testRestartPersistence(t *testing.T, databaseURL string) {
	t.Helper()
	actorID := t.Name() + time.Now().Format("150405.000000000")
	port := freePort(t)
	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Second)
	defer cancel()
	first, err := New(Config{
		DatabaseURL:   databaseURL,
		EncryptionKey: "test-encryption-key",
		InstanceID:    "test-instance",
		Port:          port,
	})
	require.NoError(t, err)
	service := first.Service()
	first.NameActor(actorID, "durable@0")
	require.NoError(t, first.RegisterActor("test", func(string, *actor.Service) actor.Actor { return struct{}{} }))
	require.NoError(t, first.Start(ctx, ctx, func(err error) { t.Errorf("unexpected host failure: %v", err) }))
	t.Cleanup(func() { require.NoError(t, first.Stop(context.WithoutCancel(ctx))) })
	require.Same(t, service, first.Service())
	state := struct {
		Time time.Time
		Name string
	}{Time: time.Now().UTC().Truncate(time.Millisecond), Name: "durable"}
	require.NoError(t, service.SetState(ctx, "test", actorID, state, nil))
	require.NoError(t, first.Stop(ctx))

	second, err := New(Config{
		DatabaseURL:   databaseURL,
		EncryptionKey: "test-encryption-key",
		InstanceID:    "test-instance",
		Port:          port,
	})
	require.NoError(t, err)
	second.NameActor(actorID, "durable@0")
	require.NoError(t, second.RegisterActor("test", func(string, *actor.Service) actor.Actor { return struct{}{} }))
	require.NoError(t, second.Start(ctx, ctx, nil))
	t.Cleanup(func() { require.NoError(t, second.Stop(context.WithoutCancel(ctx))) })
	var restored struct {
		Time time.Time
		Name string
	}
	require.NoError(t, second.Service().GetState(ctx, "test", actorID, &restored))
	require.Equal(t, state.Name, restored.Name)
	require.True(t, state.Time.Equal(restored.Time))
	require.NoError(t, second.Service().DeleteState(ctx, "test", actorID))
	require.Error(t, second.RegisterActor("late", nil))
}

func TestSQLiteHostClearsStaleLocalRegistration(t *testing.T) {
	databaseURL := "file:" + filepath.ToSlash(filepath.Join(t.TempDir(), "actors.db"))
	storeURL, err := StoreURL(databaseURL)
	require.NoError(t, err)
	port := freePort(t)
	address := net.JoinHostPort("127.0.0.1", port)

	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()

	provider, err := openProvider(ctx, storeURL)
	require.NoError(t, err)
	_, err = provider.RegisterHost(ctx, components.RegisterHostReq{Address: address})
	require.NoError(t, err)
	require.NoError(t, provider.Close())

	rt, err := New(Config{
		DatabaseURL:   databaseURL,
		EncryptionKey: "test-encryption-key",
		InstanceID:    "test-instance",
		Port:          port,
	})
	require.NoError(t, err)
	require.NoError(t, rt.Start(ctx, ctx, nil))
	t.Cleanup(func() { require.NoError(t, rt.Stop(context.WithoutCancel(ctx))) })
}

func TestSQLiteHostKeepsOtherAddressRegistration(t *testing.T) {
	databaseURL := "file:" + filepath.ToSlash(filepath.Join(t.TempDir(), "actors.db"))
	storeURL, err := StoreURL(databaseURL)
	require.NoError(t, err)
	otherAddress := net.JoinHostPort("127.0.0.1", freePort(t))
	localAddress := net.JoinHostPort("127.0.0.1", freePort(t))

	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()

	provider, err := openProvider(ctx, storeURL)
	require.NoError(t, err)
	defer func() { _ = provider.Close() }()
	registered, err := provider.RegisterHost(ctx, components.RegisterHostReq{Address: otherAddress})
	require.NoError(t, err)

	require.NoError(t, clearStaleLocalHosts(ctx, provider, localAddress))
	hosts, err := provider.ListHosts(ctx)
	require.NoError(t, err)
	require.Len(t, hosts, 1)
	require.Equal(t, registered.HostID, hosts[0].HostID)
}

func TestStandaloneSQLiteDoesNotBindUDPPort(t *testing.T) {
	databaseURL := "file:" + filepath.ToSlash(filepath.Join(t.TempDir(), "actors.db"))
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()

	// Occupy a loopback UDP port first to prove single-host Francis never opens a UDP peer listener.
	var lc net.ListenConfig
	occupied, err := lc.ListenPacket(ctx, "udp", "127.0.0.1:0")
	require.NoError(t, err)
	defer func() { require.NoError(t, occupied.Close()) }()
	port := strings.TrimPrefix(occupied.LocalAddr().String(), "127.0.0.1:")

	rt, err := New(Config{
		DatabaseURL:   databaseURL,
		EncryptionKey: "test-encryption-key",
		InstanceID:    "test-instance",
		Port:          port,
	})
	require.NoError(t, err)
	require.NoError(t, rt.Start(ctx, ctx, func(runErr error) { t.Errorf("unexpected host failure: %v", runErr) }))
	t.Cleanup(func() { require.NoError(t, rt.Stop(context.WithoutCancel(ctx))) })

	// Also prove a default-port (3551) runtime leaves 127.0.0.1:3551 unbound for UDP.
	rtDefault, err := New(Config{
		DatabaseURL:   "file:" + filepath.ToSlash(filepath.Join(t.TempDir(), "actors-default.db")),
		EncryptionKey: "test-encryption-key",
		InstanceID:    "test-instance-default",
		Port:          "3551",
	})
	require.NoError(t, err)
	require.NoError(t, rtDefault.Start(ctx, ctx, func(runErr error) { t.Errorf("unexpected host failure: %v", runErr) }))
	t.Cleanup(func() { require.NoError(t, rtDefault.Stop(context.WithoutCancel(ctx))) })
	if probe, probeErr := lc.ListenPacket(ctx, "udp", "127.0.0.1:3551"); probeErr == nil {
		require.NoError(t, probe.Close())
	}
}

func freePort(t *testing.T) string {
	t.Helper()
	var lc net.ListenConfig
	listener, err := lc.ListenPacket(t.Context(), "udp", "127.0.0.1:0")
	require.NoError(t, err)
	port := strings.TrimPrefix(listener.LocalAddr().String(), "127.0.0.1:")
	require.NoError(t, listener.Close())
	return port
}
