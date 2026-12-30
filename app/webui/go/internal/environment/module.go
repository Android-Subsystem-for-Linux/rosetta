package environment

import (
	"context"

	"github.com/danielgtaylor/huma/v2"
	"go.uber.org/fx"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	Module struct {
		service *EnvironmentService
		handler *EnvironmentHandler
	}

	Params struct {
		fx.In

		Service *EnvironmentService
	}
)

func New(p Params) *Module {
	return &Module{
		service: p.Service,
		handler: NewHandler(HandlerParams{
			EnvironmentService: p.Service,
		}),
	}
}

func (m *Module) Service() *EnvironmentService {
	if m == nil {
		return nil
	}
	return m.service
}

func (m *Module) Handler() *EnvironmentHandler {
	if m == nil {
		return nil
	}
	return m.handler
}

func (m *Module) RegisterRoutes(api huma.API, localVersion func(context.Context) *types.VersionInfo) {
	if m == nil {
		RegisterEnvironments(api, NewHandler(HandlerParams{}))
		return
	}
	*m.handler = EnvironmentHandler{ //exhaustruct:enforce
		environmentService: m.handler.environmentService,
		streamHub:          m.handler.streamHub,
		localVersion:       localVersion,
	}
	RegisterEnvironments(api, m.handler)
}

func RegisterEnvironments(api huma.API, h *EnvironmentHandler) {
	huma.Register(api, huma.Operation{
		OperationID: "listEnvironments",
		Method:      "GET",
		Path:        "/agents",
		Summary:     "List environments",
		Description: "Get a paginated list of Docker environments",
		Tags:        []string{"Environments"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, h.ListEnvironments)

	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "getEnvironment",
		Method:      "GET",
		Path:        "/agents/{id}",
		Summary:     "Get an environment",
		Description: "Get a Docker environment by ID",
		Tags:        []string{"Environments"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, authz.PermEnvironmentsRead, h.GetEnvironment)

	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "updateEnvironment",
		Method:      "PATCH",
		Path:        "/agents/{id}",
		Summary:     "Update an environment",
		Description: "Update the local Docker environment",
		Tags:        []string{"Environments"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, authz.PermEnvironmentsUpdate, h.UpdateEnvironment)

	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "testConnection",
		Method:      "POST",
		Path:        "/agents/{id}/test",
		Summary:     "Test environment connection",
		Description: "Test connectivity to the local Docker environment",
		Tags:        []string{"Environments"},
		Security:    handlerutil.DefaultOperationSecurity(),
	}, authz.PermEnvironmentsRead, h.TestConnection)

	middleware.RegisterWithPermission(api, huma.Operation{
		OperationID: "getEnvironmentVersion",
		Method:      "GET",
		Path:        "/agents/{id}/version",
		Summary:     "Get environment version",
		Description: "Get the version of the local environment",
		Tags:        []string{"Environments"},
		Security:    handlerutil.DefaultOperationSecurity(),
		Metadata:    map[string]any{authz.MetaEnvironmentAggregate: true},
	}, authz.PermEnvironmentsRead, h.GetEnvironmentVersion)
}
