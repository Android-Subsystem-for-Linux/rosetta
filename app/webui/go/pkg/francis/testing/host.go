package testing

import (
	"context"
	stdtesting "testing"
	"time"

	"github.com/italypaleale/francis/host/local"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/francis"
)

func New(t stdtesting.TB, databaseURLs ...string) *francis.Runtime {
	t.Helper()
	options := []local.HostOption{
		local.WithShutdownGracePeriod(time.Second),
		local.WithAlarmsPollInterval(110 * time.Millisecond),
		local.WithAlarmsFetchAheadInterval(time.Second),
		local.WithAlarmsLeaseDuration(2 * time.Second),
	}
	cfg := francis.Config{
		EncryptionKey: "webui-test-actor-key-32-characters",
		InstanceID:    "test",
		Port:          "3551",
		HostOptions:   options,
	}
	if len(databaseURLs) > 0 {
		cfg.DatabaseURL = databaseURLs[0]
	} else {
		cfg.UseMemoryProvider = true
	}
	runtime, err := francis.New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	return runtime
}

func Start(t stdtesting.TB, runtime *francis.Runtime) {
	t.Helper()
	appCtx, cancel := context.WithCancel(t.Context())
	t.Cleanup(func() {
		cancel()
		stopCtx, stopCancel := context.WithTimeout(context.WithoutCancel(t.Context()), 15*time.Second)
		defer stopCancel()
		if err := runtime.Stop(stopCtx); err != nil {
			t.Error(err)
		}
	})
	startupCtx, startupCancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer startupCancel()
	if err := runtime.Start(startupCtx, appCtx, func(err error) { t.Error(err); cancel() }); err != nil {
		t.Fatal(err)
	}
}
