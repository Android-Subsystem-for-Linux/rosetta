package handlers

import (
	"context"
	"log/slog"
	"net/http"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/danielgtaylor/huma/v2"
	"github.com/danielgtaylor/huma/v2/sse"

	"kit.getarcane.app/docker/streams/agg"

	activityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/activity"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	systemInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system"
	versionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/version"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	StreamParams struct {
		API                huma.API
		ActivityHandler    *activityInternal.ActivityHandler
		EnvironmentHandler *environmentInternal.EnvironmentHandler
		EventService       *eventInternal.EventService
		VersionService     *versionInternal.VersionService
		SystemService      *systemInternal.SystemService
	}

	StreamHandler struct {
		events      *eventInternal.EventService
		activity    *activityInternal.ActivityHandler
		environment *environmentInternal.EnvironmentHandler
		version     *versionInternal.VersionService
		system      *systemInternal.SystemService
	}

	StreamClientInput struct {
		Channels string `query:"channels" doc:"Comma-separated channels to subscribe to: environments, activities, events, version, webui-upgrade"`
		Limit    int    `query:"limit" default:"0" doc:"Maximum activities to include in each activities-channel snapshot"`
	}
)

const (
	clientStreamHeartbeatInterval = 15 * time.Second
	clientStreamDeadPeerTimeout   = 45 * time.Second
	clientStreamEventBuffer       = 64
	clientStreamChannelBuffer     = 16
)

var streamChannelConditions = authz.PermissionConditions{
	{
		In:         authz.ConditionInQuery,
		Field:      "channels",
		Value:      types.StreamChannelActivities,
		Permission: authz.PermActivitiesList,
	},
	{
		In:         authz.ConditionInQuery,
		Field:      "channels",
		Value:      types.StreamChannelUpgrade,
		Permission: authz.PermSystemRead,
	},
}

func RegisterStream(p StreamParams) {
	h := &StreamHandler{
		events:      p.EventService,
		activity:    p.ActivityHandler,
		environment: p.EnvironmentHandler,
		version:     p.VersionService,
		system:      p.SystemService,
	}

	sse.Register(p.API, huma.Operation{
		OperationID: "streamClient",
		Method:      http.MethodGet,
		Path:        "/stream",
		Summary:     "Multiplexed client stream",
		Description: "Streams the requested channels (environments, activities, events, version, webui-upgrade) as JSON envelopes over a single Server-Sent Events connection",
		Tags:        []string{"Stream"},
		Security:    handlerutil.DefaultOperationSecurity(),
		Metadata:    map[string]any{authz.MetaPermissionConditions: streamChannelConditions},
		Middlewares: huma.Middlewares{func(ctx huma.Context, next func(huma.Context)) {
			httpx.SetStreamHeaders(ctx)
			next(ctx)
		}},
		// Ungated: each channel checks its own permission; a caller with none gets a heartbeat-only stream.
	}, map[string]any{"message": types.StreamEvent{}}, h.StreamClient)
}

func (h *StreamHandler) StreamClient(ctx context.Context, input *StreamClientInput, send sse.Sender) {
	ps, _ := middleware.PermissionsFromContext(ctx)
	releaseDeadPeerTimeout, timeoutErr := httpx.AcquireDeadPeerTimeout(ctx, clientStreamDeadPeerTimeout)
	if timeoutErr != nil {
		slog.DebugContext(ctx, "could not bound client stream dead-peer timeout", "error", timeoutErr)
	}
	defer releaseDeadPeerTimeout()

	requested := make(map[string]bool, 6)
	for name := range strings.SplitSeq(input.Channels, ",") {
		if trimmed := strings.TrimSpace(strings.ToLower(name)); trimmed != "" {
			requested[trimmed] = true
		}
	}
	producers := make([]agg.Producer[types.StreamEvent], 0, 6)

	if requested[types.StreamChannelEnvironments] {
		// Ungated like listEnvironments; the producer filters to the caller's accessible environments.
		producers = append(producers, forwardStreamChannel(
			types.StreamChannelEnvironments,
			func(channel string, event types.EnvironmentStreamEvent) types.StreamEvent {
				return types.StreamEvent{Channel: channel, Environment: &event, Timestamp: event.Timestamp}
			},
			func(producerCtx context.Context, events chan<- types.EnvironmentStreamEvent) {
				h.environment.RunStreamProducer(producerCtx, ps, events)
			},
		))
	}

	if requested[types.StreamChannelActivities] {
		wrapActivity := func(channel string, event types.ActivityStreamEvent) types.StreamEvent {
			return types.StreamEvent{Channel: channel, Activity: &event, Timestamp: event.Timestamp}
		}
		activityPerms := streamChannelConditions.Required("channels", types.StreamChannelActivities)
		if !slices.ContainsFunc(activityPerms, func(perm string) bool {
			return !ps.Allows(perm, environmentInternal.LocalEnvironmentID)
		}) {
			producers = append(producers, forwardStreamChannel(
				types.StreamChannelActivities, wrapActivity,
				func(producerCtx context.Context, events chan<- types.ActivityStreamEvent) {
					h.activity.RunLocalStreamProducer(producerCtx, input.Limit, events)
				},
			))
		}
		if !slices.ContainsFunc(activityPerms, func(perm string) bool {
			return !ps.AllowsAny(perm)
		}) {
			producers = append(producers, forwardStreamChannel(
				types.StreamChannelActivities, wrapActivity,
				func(producerCtx context.Context, events chan<- types.ActivityStreamEvent) {
					h.activity.RunRemoteStreamPollers(producerCtx, ps, input.Limit, events)
				},
			))
		}
	}

	if requested[types.StreamChannelEvents] {
		producers = append(producers, forwardStreamChannel(
			types.StreamChannelEvents,
			func(channel string, event types.EventStreamEvent) types.StreamEvent {
				return types.StreamEvent{Channel: channel, EventLog: &event, Timestamp: event.Timestamp}
			},
			func(producerCtx context.Context, events chan<- types.EventStreamEvent) {
				h.events.RunStreamProducer(producerCtx, ps, events)
			},
		))
	}

	if requested[types.StreamChannelEvents] || requested[types.StreamChannelActivities] {
		producers = append(producers, func(producerCtx context.Context, _ chan<- types.StreamEvent) {
			h.environment.RunRemoteChangePollers(producerCtx, ps)
		})
	}

	if requested[types.StreamChannelVersion] {
		// Ungated like GET /app/version.
		producers = append(producers, forwardStreamChannel(
			types.StreamChannelVersion,
			func(channel string, event types.VersionStreamEvent) types.StreamEvent {
				return types.StreamEvent{Channel: channel, Version: &event, Timestamp: event.Timestamp}
			},
			h.version.RunStreamProducer,
		))
	}

	if requested[types.StreamChannelUpgrade] && !slices.ContainsFunc(streamChannelConditions.Required("channels", types.StreamChannelUpgrade), func(perm string) bool {
		return !ps.Allows(perm, environmentInternal.LocalEnvironmentID)
	}) {
		producers = append(producers, forwardStreamChannel(
			types.StreamChannelUpgrade,
			func(channel string, job types.UpgradeJob) types.StreamEvent {
				job.Results = slices.DeleteFunc(slices.Clone(job.Results), func(r types.UpgradeJobResult) bool {
					return !ps.Allows(authz.PermSystemRead, r.EnvironmentID)
				})
				return types.StreamEvent{Channel: channel, Upgrade: &job, Timestamp: time.Now()}
			},
			h.system.RunUpgradeStreamProducer,
		))
	}

	streamCtx, cancel := context.WithCancel(ctx)
	events := make(chan types.StreamEvent, clientStreamEventBuffer)
	var running sync.WaitGroup
	for _, producer := range producers {
		running.Go(func() {
			producer(streamCtx, events)
		})
	}
	defer running.Wait()
	defer cancel()

	heartbeat := time.NewTicker(clientStreamHeartbeatInterval)
	defer heartbeat.Stop()

	for {
		var envelope types.StreamEvent
		select {
		case <-streamCtx.Done():
			return
		case envelope = <-events:
		case <-heartbeat.C:
			envelope = types.StreamEvent{Type: "heartbeat", Timestamp: time.Now()}
		}
		if streamCtx.Err() != nil {
			return
		}
		if err := send.Data(envelope); err != nil {
			slog.DebugContext(ctx, "client stream disconnected", "error", err)
			return
		}
	}
}

func forwardStreamChannel[T any](
	channel string,
	wrap func(string, T) types.StreamEvent,
	producer func(context.Context, chan<- T),
) agg.Producer[types.StreamEvent] {
	return func(ctx context.Context, out chan<- types.StreamEvent) {
		inner := make(chan T, clientStreamChannelBuffer)

		var worker sync.WaitGroup
		worker.Go(func() {
			defer close(inner)
			producer(ctx, inner)
		})
		defer worker.Wait()

		for event := range inner {
			if !agg.Send(ctx, out, wrap(channel, event)) {
				return
			}
		}
	}
}
