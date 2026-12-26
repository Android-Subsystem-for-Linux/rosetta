package port

import (
	"context"

	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	PortHandler struct {
		portService *PortService
	}

	ListPortsInput struct {
		EnvironmentID string `path:"id" doc:"Environment ID"`
		Search        string `query:"search" doc:"Search query"`
		Sort          string `query:"sort" doc:"Column to sort by"`
		Order         string `query:"order" default:"asc" doc:"Sort direction (asc or desc)"`
		Start         int    `query:"start" default:"0" doc:"Start index for pagination"`
		Limit         int    `query:"limit" default:"20" doc:"Number of items per page"`
	}
)

func (h *PortHandler) ListPorts(ctx context.Context, input *ListPortsInput) (*handlerutil.Page[types.PortMapping], error) {
	params := handlerutil.PaginationParams(input.Start, input.Limit, input.Sort, input.Order, input.Search)

	if _, ok := httpx.EnvironmentScopeFromContext(ctx); ok {
		body, err := handlerutil.AggregatePaginated(ctx, h.portService.buildPortPaginationConfig(), params)
		if err != nil {
			return nil, huma.Error500InternalServerError("failed to list ports: " + err.Error())
		}
		return &handlerutil.Page[types.PortMapping]{Body: body}, nil
	}

	if ps, ok := middleware.PermissionsFromContext(ctx); ok && !ps.Allows(authz.PermContainersList, input.EnvironmentID) {
		return nil, huma.Error403Forbidden("permission denied: " + authz.PermContainersList)
	}

	items, paginationResp, err := h.portService.ListPortsPaginated(ctx, params)
	if err != nil {
		return nil, huma.Error500InternalServerError("failed to list ports: " + err.Error())
	}

	return &handlerutil.Page[types.PortMapping]{
		Body: types.Paginated[types.PortMapping]{
			Success:    true,
			Data:       items,
			Pagination: handlerutil.PaginationResponse(paginationResp),
		},
	}, nil
}
