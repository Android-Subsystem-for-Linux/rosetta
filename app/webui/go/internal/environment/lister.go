package environment

import (
	"context"
	"fmt"
	"slices"
	"strings"

	"go.uber.org/fx"

	kit "kit.getarcane.app"
	"kit.getarcane.app/mapping"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/pagination"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	Lister struct {
		db     *database.DB
		config *config.Config
	}

	ListerParams struct {
		fx.In

		DB     *database.DB
		Config *config.Config
	}
)

func NewLister(p ListerParams) *Lister {
	return &Lister{
		db:     p.DB,
		config: p.Config,
	}
}

func (l *Lister) ListAccessibleEnvironments(ctx context.Context, ps *authz.PermissionSet, params pagination.QueryParams) (types.Paginated[types.Environment], error) {
	envs, page, err := l.ListEnvironmentsPaginated(ctx, params, ps.AccessibleEnvironmentIDs())
	if err != nil {
		return types.Paginated[types.Environment]{}, err
	}
	rows := make([]types.Environment, 0, len(envs))
	for _, env := range envs {
		rows = append(rows, l.ApplyRuntimeState(env))
	}
	return types.Paginated[types.Environment]{
		Success:    true,
		Data:       rows,
		Pagination: handlerutil.PaginationResponse(page),
	}, nil
}

func (l *Lister) ListEnvironmentsPaginated(ctx context.Context, params pagination.QueryParams, accessibleEnvIDs []string) ([]types.Environment, pagination.Response, error) {
	var envs []Environment
	q := l.db.WithContext(ctx).Model(&Environment{}).Where("hidden = ?", false)
	// nil means no restriction; a non-nil slice limits results, so an empty one matches nothing.
	switch {
	case accessibleEnvIDs == nil:
	case len(accessibleEnvIDs) == 0:
		q = q.Where("1 = 0")
	default:
		q = q.Where("id IN ?", accessibleEnvIDs)
	}

	if term := strings.TrimSpace(params.Search); term != "" {
		searchPattern := "%" + term + "%"
		q = q.Where(
			"name LIKE ? OR api_url LIKE ?",
			searchPattern, searchPattern,
		)
	}

	q = pagination.ApplyFilter(q, "status", params.Filters["status"])
	q = pagination.ApplyBooleanFilter(q, "enabled", params.Filters["enabled"])

	paginationResp, err := pagination.PaginateAndSortDB(params, q, &envs)
	if err != nil {
		return nil, pagination.Response{}, fmt.Errorf("failed to paginate environments: %w", err)
	}

	out, mapErr := mapping.MapSlice[Environment, types.Environment](envs)
	if mapErr != nil {
		return nil, pagination.Response{}, fmt.Errorf("failed to map environments: %w", mapErr)
	}

	if accessibleEnvIDs != nil {
		out = slices.DeleteFunc(out, func(item types.Environment) bool { return !slices.Contains(accessibleEnvIDs, item.ID) })
	}

	return out, paginationResp, nil
}

func (l *Lister) ApplyRuntimeState(env types.Environment) types.Environment {
	localEnabled := l.config == nil || l.config.LocalDockerEnabled
	return types.Environment{ //exhaustruct:enforce
		ID:                 env.ID,
		Name:               env.Name,
		ApiUrl:             env.ApiUrl,
		Status:             env.Status,
		Enabled:            env.Enabled,
		LastSeen:           env.LastSeen,
		LocalDockerEnabled: kit.Ternary(env.ID == LocalEnvironmentID, new(localEnabled), nil),
	}
}
