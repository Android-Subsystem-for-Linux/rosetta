package activity

import (
	"cmp"
	"context"
	"errors"
	"maps"
	"strings"
	"time"

	"github.com/danielgtaylor/huma/v2"
	"gorm.io/gorm"

	kit "kit.getarcane.app"
	"kit.getarcane.app/docker/streams/agg"

	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/pagination"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	ActivityHandler struct {
		activityService *ActivityService
		environment     EnvironmentDependencies
	}

	EnvironmentDependencies struct {
		ResolveEnvironmentName func(context.Context, string) string
	}

	ListActivitiesInput struct {
		EnvironmentID string `path:"id" doc:"Environment ID"`
		Search        string `query:"search" doc:"Search query"`
		Sort          string `query:"sort" doc:"Column to sort by"`
		Order         string `query:"order" default:"desc" doc:"Sort direction"`
		Status        string `query:"status" doc:"Filter by activity status"`
		Type          string `query:"type" doc:"Filter by activity type"`
		ResourceType  string `query:"resourceType" doc:"Filter by resource type"`
		Start         int    `query:"start" default:"0" doc:"Start index; on a multi-environment request it applies to each environment"`
		Limit         int    `query:"limit" default:"50" doc:"Limit; on a multi-environment request it applies to each environment"`
		IncludeTotal  bool   `query:"includeTotal" doc:"Return exact totalItems and totalPages; otherwise they are -1 and hasNextPage reports whether more rows exist"`
	}

	GetActivityInput struct {
		EnvironmentID string `path:"id" doc:"Environment ID"`
		ActivityID    string `path:"activityId" doc:"Activity ID"`
		Limit         int    `query:"limit" default:"500" doc:"Maximum messages to return"`
	}

	StreamAllActivitiesInput struct {
		Limit int `query:"limit" default:"50" doc:"Snapshot limit per environment"`
	}

	ActivityActionInput struct {
		EnvironmentID string `path:"id" doc:"Environment ID"`
		ActivityID    string `path:"activityId" doc:"Activity ID"`
		Action        string `query:"action" required:"true" enum:"cancel" doc:"Activity action"`
		RequestedBy   string `query:"requestedBy" doc:"Display name to attribute the cancellation to (used when proxying to a remote environment)"`
	}
)

const (
	activityStreamHeartbeatInterval = 15 * time.Second
)

func NewHandler(activityService *ActivityService, localEnvironment EnvironmentDependencies) *ActivityHandler {
	return &ActivityHandler{
		activityService: activityService,
		environment:     localEnvironment,
	}
}

func (h *ActivityHandler) ListActivities(ctx context.Context, input *ListActivitiesInput) (*handlerutil.Page[types.Activity], error) {
	if _, ok := httpx.EnvironmentScopeFromContext(ctx); ok {
		body, err := h.activityService.AggregateActivities(ctx, activityListParams(input))
		if err != nil {
			return nil, huma.Error500InternalServerError(err.Error())
		}
		return &handlerutil.Page[types.Activity]{Body: body}, nil
	}
	if input.EnvironmentID != "0" {
		return nil, huma.Error404NotFound("Environment not found")
	}

	params := activityListParams(input)

	activities, paginationResp, err := h.activityService.ListActivitiesPaginated(ctx, input.EnvironmentID, params)
	if err != nil {
		return nil, huma.Error500InternalServerError(err.Error())
	}
	h.applyActivitySourceLabels(ctx, input.EnvironmentID, activities)

	return &handlerutil.Page[types.Activity]{
		Body: types.Paginated[types.Activity]{
			Success:    true,
			Data:       activities,
			Pagination: handlerutil.PaginationResponse(paginationResp),
		},
	}, nil
}

func (h *ActivityHandler) GetActivity(ctx context.Context, input *GetActivityInput) (*handlerutil.Out[types.ActivityDetail], error) {
	if input.ActivityID == "" {
		return nil, huma.Error400BadRequest("activity id is required")
	}
	if input.EnvironmentID != "0" {
		return nil, huma.Error404NotFound("Environment not found")
	}

	detail, err := h.activityService.GetActivityDetail(ctx, input.EnvironmentID, input.ActivityID, input.Limit)
	if err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return nil, huma.Error404NotFound("activity not found")
		}
		return nil, huma.Error500InternalServerError(err.Error())
	}
	if !canReadJobActivity(ctx, detail.Activity, authz.PermActivitiesRead) {
		return nil, huma.Error404NotFound("activity not found")
	}
	h.applyActivitySourceLabel(ctx, input.EnvironmentID, &detail.Activity)

	return &handlerutil.Out[types.ActivityDetail]{
		Body: types.ApiResponse[types.ActivityDetail]{
			Success: true,
			Data:    *detail,
		},
	}, nil
}

func (h *ActivityHandler) ClearHistory(ctx context.Context, input *types.EnvironmentInput) (*handlerutil.Out[types.ActivityClearHistoryResult], error) {
	if input.EnvironmentID != "0" {
		return nil, huma.Error404NotFound("Environment not found")
	}
	deleted, err := h.activityService.DeleteHistory(ctx, input.EnvironmentID)
	if err != nil {
		return nil, huma.Error500InternalServerError(err.Error())
	}

	return &handlerutil.Out[types.ActivityClearHistoryResult]{
		Body: types.ApiResponse[types.ActivityClearHistoryResult]{
			Success: true,
			Data:    types.ActivityClearHistoryResult{Deleted: deleted},
		},
	}, nil
}

func (h *ActivityHandler) CancelActivity(ctx context.Context, input *ActivityActionInput) (*handlerutil.Out[types.Activity], error) {
	if input.ActivityID == "" {
		return nil, huma.Error400BadRequest("activity id is required")
	}
	if input.EnvironmentID != "0" {
		return nil, huma.Error404NotFound("Environment not found")
	}

	requestedBy := strings.TrimSpace(input.RequestedBy)
	if user, ok := handlerutil.CurrentUserFromContext(ctx); ok && user != nil {
		requestedBy = cmp.Or(strings.TrimSpace(kit.FromPtr(user.DisplayName)), strings.TrimSpace(user.Username), requestedBy)
	}
	cancelled, err := h.activityService.CancelActivity(ctx, input.EnvironmentID, input.ActivityID, requestedBy)
	if err != nil {
		switch {
		case errors.Is(err, gorm.ErrRecordNotFound):
			return nil, huma.Error404NotFound("activity not found")
		case errors.Is(err, ErrActivityNotCancelable):
			return nil, huma.Error409Conflict("activity is not running")
		default:
			return nil, huma.Error500InternalServerError(err.Error())
		}
	}
	h.applyActivitySourceLabel(ctx, input.EnvironmentID, cancelled)

	return &handlerutil.Out[types.Activity]{
		Body: types.ApiResponse[types.Activity]{
			Success: true,
			Data:    *cancelled,
		},
	}, nil
}

func (h *ActivityHandler) RunLocalStreamProducer(ctx context.Context, limit int, events chan<- types.ActivityStreamEvent) {
	sendSnapshot := func() bool {
		activities, _, err := h.activityService.ListActivitiesPaginated(ctx, "0", pagination.QueryParams{
			Limit:     min(kit.Ternary(limit <= 0, 50, limit), 100),
			SkipCount: true,
		})
		if err != nil {
			if ctx.Err() == nil {
				agg.Send(ctx, events, types.ActivityStreamEvent{
					Type:          "error",
					EnvironmentID: "0",
					Error:         err.Error(),
					Timestamp:     time.Now(),
				})
			}
			return false
		}
		h.applyActivitySourceLabels(ctx, "0", activities)
		return agg.Send(ctx, events, types.ActivityStreamEvent{
			Type:          "snapshot",
			EnvironmentID: "0",
			Activities:    activities,
			Timestamp:     time.Now(),
		})
	}

	eventCh, missedEvents, unsubscribe := h.activityService.pubsub.Subscribe("0")
	defer unsubscribe()

	snapshotOK := sendSnapshot()

	ticker := time.NewTicker(activityStreamHeartbeatInterval)
	defer ticker.Stop()

	for {
		select {
		case <-ctx.Done():
			return
		case event, ok := <-eventCh:
			if !ok {
				return
			}
			if !h.canReadActivityStreamEvent(ctx, event) {
				continue
			}
			event.EnvironmentID = "0"
			if event.Activity != nil {
				h.applyActivitySourceLabel(ctx, "0", event.Activity)
			}
			if len(event.Activities) > 0 {
				h.applyActivitySourceLabels(ctx, "0", event.Activities)
			}
			if !agg.Send(ctx, events, event) {
				return
			}
		case <-ticker.C:
			if !snapshotOK || missedEvents() {
				snapshotOK = sendSnapshot()
			}
		}
	}
}

func (h *ActivityHandler) applyActivitySourceLabels(ctx context.Context, environmentID string, activities []types.Activity) {
	sourceID := cmp.Or(environmentID, environmentInternal.LocalEnvironmentID)
	sourceName := environmentInternal.DisplayName(sourceID, "")
	if h.environment.ResolveEnvironmentName != nil {
		sourceName = h.environment.ResolveEnvironmentName(ctx, sourceID)
	}
	for i := range activities {
		applyActivitySource(&activities[i], sourceID, sourceName)
	}
}

func (h *ActivityHandler) applyActivitySourceLabel(ctx context.Context, environmentID string, item *types.Activity) {
	items := []types.Activity{*item}
	h.applyActivitySourceLabels(ctx, environmentID, items)
	*item = items[0]
}

func applyActivitySource(item *types.Activity, sourceID, sourceName string) {
	item.SourceEnvironmentID = sourceID
	item.SourceEnvironmentName = sourceName
	item.EnvironmentID = sourceID
	if item.Type == types.ActivityTypeJobRun && item.Metadata != nil {
		item.Metadata = maps.Clone(item.Metadata)
		item.Metadata["environmentId"] = sourceID
	}
}

func activityListParams(input *ListActivitiesInput) pagination.QueryParams {
	params := handlerutil.PaginationParams(input.Start, input.Limit, input.Sort, input.Order, input.Search)
	params.SkipCount = !input.IncludeTotal
	maps.Copy(params.Filters, map[string]string{
		"status":       input.Status,
		"type":         input.Type,
		"resourceType": input.ResourceType,
	})
	return params
}
