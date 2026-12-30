package environment

import (
	"context"
	"errors"
	"log/slog"
	"maps"
	"net/http"
	"slices"
	"time"

	"github.com/danielgtaylor/huma/v2"

	kit "kit.getarcane.app"
	"kit.getarcane.app/docker/streams/agg"
	"kit.getarcane.app/mapping"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	EnvironmentHandler struct {
		environmentService *EnvironmentService
		streamHub          *agg.Hub[[]types.Environment]
		localVersion       func(context.Context) *types.VersionInfo
	}

	ListEnvironmentsInput struct {
		Search string `query:"search" doc:"Search query for filtering by name or API URL"`
		Sort   string `query:"sort" doc:"Column to sort by"`
		Order  string `query:"order" default:"asc" doc:"Sort direction (asc or desc)"`
		Start  int    `query:"start" default:"0" doc:"Start index for pagination"`
		Limit  int    `query:"limit" default:"20" doc:"Items per page"`
	}

	GetEnvironmentInput struct {
		ID string `path:"id" doc:"Environment ID"`
	}

	UpdateEnvironmentInput struct {
		ID string `path:"id" doc:"Environment ID"`
		types.Update[types.Environment]
	}

	TestConnectionInput struct {
		ID string `path:"id" doc:"Environment ID"`
	}

	GetEnvironmentVersionInput struct {
		ID string `path:"id" doc:"Environment ID"`
	}

	HandlerParams struct {
		EnvironmentService *EnvironmentService
	}
)

const (
	// Safety net for writes that bypass the runtime-change signal.
	environmentStreamReloadInterval = 60 * time.Second
	environmentStreamRefreshFloor   = 30 * time.Second
	environmentStreamHubKey         = "environments"
)

func NewHandler(p HandlerParams) *EnvironmentHandler {
	return &EnvironmentHandler{
		environmentService: p.EnvironmentService,
		streamHub:          &agg.Hub[[]types.Environment]{},
	}
}

func (h *EnvironmentHandler) ListEnvironments(ctx context.Context, input *ListEnvironmentsInput) (*handlerutil.Page[types.Environment], error) {
	ps, ok := middleware.PermissionsFromContext(ctx)
	if !ok {
		return nil, huma.Error403Forbidden("permission denied")
	}

	params := handlerutil.PaginationParams(input.Start, input.Limit, input.Sort, input.Order, input.Search)
	page, err := h.environmentService.ListAccessibleEnvironments(ctx, ps, params)
	if err != nil {
		return nil, huma.Error500InternalServerError("Failed to fetch environments")
	}

	return &handlerutil.Page[types.Environment]{Body: page}, nil
}

func (h *EnvironmentHandler) RunStreamProducer(ctx context.Context, ps *authz.PermissionSet, events chan<- types.EnvironmentStreamEvent) {
	var lastFingerprint uint64
	var haveFingerprint bool
	var lastSentAt time.Time
	accessibleEnvIDs := ps.AccessibleEnvironmentIDs()

	h.streamHub.Subscribe(ctx, environmentStreamHubKey, func(ctx context.Context, publish func([]types.Environment)) {
		changes, unsubscribe := h.environmentService.SubscribeRuntimeChanges()
		defer unsubscribe()

		reload := func() {
			envs, err := h.environmentService.ListVisibleEnvironments(ctx)
			if err != nil {
				if ctx.Err() == nil {
					slog.WarnContext(ctx, "environment stream failed to list environments", "error", err)
				}
				return
			}
			applied := make([]types.Environment, 0, len(envs))
			for _, row := range envs {
				applied = append(applied, h.environmentService.ApplyRuntimeState(row))
			}
			publish(applied)
		}

		reload()

		reloadTicker := time.NewTicker(environmentStreamReloadInterval)
		defer reloadTicker.Stop()

		for {
			select {
			case <-ctx.Done():
				return
			case <-changes:
				reload()
			case <-reloadTicker.C:
				reload()
			}
		}
	}, func(all []types.Environment) bool {
		// all is shared across subscribers, so filter a copy.
		envs := slices.Clone(all)
		if accessibleEnvIDs != nil {
			envs = slices.DeleteFunc(envs, func(env types.Environment) bool { return !slices.Contains(accessibleEnvIDs, env.ID) })
		}
		fingerprint := kit.Fingerprint(envs)
		if haveFingerprint && fingerprint == lastFingerprint && time.Since(lastSentAt) < environmentStreamRefreshFloor {
			return true
		}
		lastFingerprint = fingerprint
		haveFingerprint = true
		lastSentAt = time.Now()

		return agg.Send(ctx, events, types.EnvironmentStreamEvent{
			Type:         "snapshot",
			Environments: envs,
			Timestamp:    time.Now(),
		})
	})
}

func (h *EnvironmentHandler) GetEnvironment(ctx context.Context, input *GetEnvironmentInput) (*handlerutil.Out[types.Environment], error) {
	if input.ID != LocalEnvironmentID {
		return nil, huma.Error404NotFound("Environment not found")
	}
	env, err := h.environmentService.GetEnvironmentByID(ctx, input.ID)
	if err != nil {
		return nil, huma.Error404NotFound("Environment not found")
	}

	out, mapErr := mapping.MapOne[*Environment, types.Environment](env)
	if mapErr != nil {
		return nil, huma.Error500InternalServerError("Failed to map environment")
	}
	out = h.environmentService.ApplyRuntimeState(out)

	return &handlerutil.Out[types.Environment]{
		Body: types.ApiResponse[types.Environment]{
			Success: true,
			Data:    out,
		},
	}, nil
}

func (h *EnvironmentHandler) UpdateEnvironment(ctx context.Context, input *UpdateEnvironmentInput) (*handlerutil.Out[types.Environment], error) {
	if input.ID != LocalEnvironmentID {
		return nil, huma.Error404NotFound("Environment not found")
	}
	submitted, err := input.SubmittedFields()
	if err != nil {
		return nil, huma.Error400BadRequest("Invalid environment update body")
	}

	updates := map[string]any{
		"name": input.Body.Name,
	}
	maps.DeleteFunc(updates, func(column string, _ any) bool {
		return !submitted[column]
	})

	updated, updateErr := h.environmentService.UpdateEnvironment(ctx, input.ID, updates)
	if updateErr != nil {
		apiErr := common.ToAPIError(updateErr)
		if apiErr.HTTPStatus() == http.StatusInternalServerError {
			return nil, huma.Error500InternalServerError("Failed to update environment")
		}
		return nil, huma.NewError(apiErr.HTTPStatus(), apiErr.Message)
	}

	if updated.Enabled {
		go func(syncCtx context.Context, envID, envName string) {
			status, testErr := h.environmentService.TestConnection(syncCtx, envID)
			if testErr != nil {
				slog.WarnContext(syncCtx, "Failed to test connection after environment update",
					"environmentId", envID, "environmentName", envName, "status", status, "error", testErr)
			}
		}(context.WithoutCancel(ctx), input.ID, updated.Name)
	}

	out, mapErr := mapping.MapOne[*Environment, types.Environment](updated)
	if mapErr != nil {
		return nil, huma.Error500InternalServerError("Failed to map environment")
	}
	out = h.environmentService.ApplyRuntimeState(out)
	return &handlerutil.Out[types.Environment]{
		Body: types.ApiResponse[types.Environment]{
			Success: true,
			Data:    out,
		},
	}, nil
}

func (h *EnvironmentHandler) TestConnection(ctx context.Context, input *TestConnectionInput) (*handlerutil.Out[types.EnvironmentTest], error) {
	status, err := h.environmentService.TestConnection(ctx, input.ID)
	if errors.Is(err, ErrEnvironmentNotFound) {
		return nil, huma.Error404NotFound(err.Error())
	}
	if err != nil {
		return &handlerutil.Out[types.EnvironmentTest]{
			Body: types.ApiResponse[types.EnvironmentTest]{
				Success: false,
				Data:    types.EnvironmentTest{Status: status, Message: new(err.Error())},
			},
		}, err
	}

	return &handlerutil.Out[types.EnvironmentTest]{
		Body: types.ApiResponse[types.EnvironmentTest]{
			Success: true,
			Data:    types.EnvironmentTest{Status: status},
		},
	}, nil
}

func (h *EnvironmentHandler) GetEnvironmentVersion(ctx context.Context, input *GetEnvironmentVersionInput) (*handlerutil.Out[types.VersionInfo], error) {
	if _, ok := httpx.EnvironmentScopeFromContext(ctx); ok {
		body, err := httpx.CollectEnvironmentData(ctx, nil, func([]types.EnvironmentData[types.VersionInfo]) types.VersionInfo {
			return types.VersionInfo{}
		})
		if err != nil {
			return nil, huma.Error500InternalServerError("Failed to get environment versions: " + err.Error())
		}
		return &handlerutil.Out[types.VersionInfo]{Body: body}, nil
	}

	if input.ID != LocalEnvironmentID {
		return nil, huma.Error404NotFound("Environment not found")
	}
	if _, err := h.environmentService.GetEnvironmentByID(ctx, input.ID); err != nil {
		return nil, huma.Error404NotFound("Environment not found")
	}

	reqCtx, cancel := context.WithTimeout(ctx, 15*time.Second)
	defer cancel()

	versionInfo := *h.localVersion(reqCtx)
	if updateErr := h.environmentService.UpdateEnvironmentHeartbeat(ctx, input.ID); updateErr != nil {
		slog.WarnContext(ctx, "Failed to update environment heartbeat", "environmentId", input.ID, "error", updateErr)
	}

	return &handlerutil.Out[types.VersionInfo]{
		Body: types.ApiResponse[types.VersionInfo]{
			Success: true,
			Data:    versionInfo,
		},
	}, nil
}
