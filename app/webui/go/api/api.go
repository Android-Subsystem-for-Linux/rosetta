package api

import (
	"context"
	"maps"
	"net/http"
	"time"

	"github.com/danielgtaylor/huma/v2"
	"github.com/danielgtaylor/huma/v2/adapters/humaecho"
	"github.com/danielgtaylor/huma/v2/sse"
	"github.com/labstack/echo/v5"
	"go.uber.org/fx"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/api/handlers"
	activityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/activity"
	apikeyInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/apikey"
	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	buildInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/build"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/config"
	containerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/container"
	diagnosticsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/diagnostics"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	eventInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/event"
	gitopsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/gitops"
	gitrepoInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/gitrepo"
	healthInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/health"
	imageInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/image"
	imageupdateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/imageupdate"
	jobInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/job"
	metricsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/metrics"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/middleware"
	networkInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/network"
	portInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/port"
	projectInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/project"
	registryInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/registry"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	s3Internal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/s3"
	settingsInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/settings"
	systemInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/system"
	updaterInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/updater"
	uploadInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/upload"
	variableInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/variable"
	versionInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/version"
	volumeInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/volume"
	vulnerabilityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/vulnerability"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/agent"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/jsonx"
)

type (
	HandlerDeps struct {
		fx.In

		Project            *projectInternal.Module
		EnvironmentService *environmentInternal.EnvironmentService
		Settings           *settingsInternal.Module
		JobSchedule        *jobInternal.Module
		Container          *containerInternal.Module
		Image              *imageInternal.Module
		Build              *buildInternal.BuildService
		Volume             *volumeInternal.Module
		S3Destination      *s3Internal.Module
		Network            *networkInternal.NetworkService
		Port               *portInternal.PortService
		ImageUpdate        *imageupdateInternal.Module
		AuthService        *authInternal.AuthService
		ApiKeyService      *apikeyInternal.ApiKeyService
		RoleService        *roleInternal.RoleService
		Docker             *dockerInternal.DockerClientService
		ContainerRegistry  *registryInternal.Module
		System             *systemInternal.Module
		Diagnostics        *diagnosticsInternal.DiagnosticsService
		Updater            *updaterInternal.Module
		Event              *eventInternal.Module
		Activity           *activityInternal.Module
		Version            *versionInternal.VersionService
		GitRepository      *gitrepoInternal.Module
		GitOpsSync         *gitopsInternal.Module
		Vulnerability      *vulnerabilityInternal.Module
		Variable           *variableInternal.Module
		Upload             *uploadInternal.Module
		Health             *healthInternal.Module
		Metrics            *metricsInternal.Module
	}

	SetupParams struct {
		Echo        *echo.Echo
		Group       *echo.Group
		AppContext  handlerutil.ActivityAppContext
		Config      *config.Config
		Deps        HandlerDeps
		ManagerDeps ManagerHandlerDeps
		Tunnel      *agent.TunnelServer
	}
)

const (
	openAPIPath = "/openapi"
	schemasPath = "/schemas"
)

var featureRoutes []func(huma.API, SetupParams)

func SetupAPI(p SetupParams) *authz.OperationRecorder {
	p.Echo.JSONSerializer = jsonx.Serializer{}
	sse.WriteTimeout = time.Hour

	humaConfig := huma.DefaultConfig("Rosetta WebUI API", config.Version)
	humaConfig.Formats = maps.Clone(humaConfig.Formats)
	humaConfig.Formats["application/json"] = jsonx.HumaFormat
	humaConfig.Formats["json"] = jsonx.HumaFormat
	humaConfig.Info.Description = "Rosetta container management API"
	humaConfig.OpenAPIPath = openAPIPath
	humaConfig.SchemasPath = schemasPath
	humaConfig.DocsPath = ""
	humaConfig.Servers = []*huma.Server{{URL: p.Config.GetAppURL() + "/api"}}
	humaConfig.Components.SecuritySchemes = map[string]*huma.SecurityScheme{
		"BearerAuth": {
			Type:         "http",
			Scheme:       "bearer",
			BearerFormat: "JWT",
			Description:  "JWT Bearer token authentication",
		},
		"ApiKeyAuth": {
			Type:        "apiKey",
			In:          "header",
			Name:        "X-API-Key",
			Description: "API Key authentication",
		},
	}
	humaConfig.Security = []map[string][]string{
		{"BearerAuth": {}},
		{"ApiKeyAuth": {}},
	}
	for t, alias := range schemaTypeAliases {
		humaConfig.Components.Schemas.RegisterTypeAlias(t, alias)
	}

	api := &authz.OperationRecorder{API: humaecho.NewWithGroup(p.Echo, p.Group, humaConfig)}

	api.UseMiddleware(authInternal.NewHumaMiddleware(authInternal.HumaMiddlewareParams{
		API:              api,
		AuthService:      p.Deps.AuthService,
		APIKeyService:    p.Deps.ApiKeyService,
		PermResolver:     p.Deps.RoleService,
		EnvTokenResolver: p.Deps.EnvironmentService,
		Config:           p.Config,
	}))
	api.UseMiddleware(middleware.NewActivityBatchID())
	registerNormalization(api)

	p.Deps.Health.RegisterRoutes(api)
	p.Deps.Project.RegisterRoutes(api, p.AppContext)
	versionInternal.RegisterVersion(api, p.Deps.Version)
	p.Deps.Event.RegisterRoutes(api, p.Deps.EnvironmentService.ResolveEventEnvironmentByAccessToken)
	p.Deps.Activity.RegisterRoutes(api)
	p.Deps.ContainerRegistry.RegisterRoutes(api)
	p.Deps.Variable.RegisterRoutes(api, p.Config)
	p.Deps.Image.RegisterRoutes(api, p.AppContext)
	p.Deps.Upload.RegisterRoutes(api)
	buildInternal.RegisterBuildWorkspaces(api, p.Deps.Build, p.Deps.Upload.Service())
	p.Deps.ImageUpdate.RegisterRoutes(api, p.AppContext)
	p.Deps.Settings.RegisterRoutes(api)
	p.Deps.S3Destination.RegisterRoutes(api)
	p.Deps.JobSchedule.RegisterRoutes(api)
	p.Deps.Volume.RegisterRoutes(api, p.AppContext)
	p.Deps.Container.RegisterRoutes(api, p.AppContext)
	portInternal.RegisterPorts(api, p.Deps.Port)
	p.Deps.Metrics.RegisterRoutes(api)
	networkInternal.RegisterNetworks(api, p.Deps.Network, p.Deps.Docker, p.Deps.Activity.Service(), p.AppContext)
	p.Deps.Updater.RegisterRoutes(api, p.AppContext)
	p.Deps.System.RegisterRoutes(api, p.AppContext)
	handlers.RegisterDiagnostics(api, p.Deps.Diagnostics)
	p.Deps.GitRepository.RegisterRoutes(api)
	p.Deps.GitOpsSync.RegisterRoutes(api)
	p.Deps.Vulnerability.RegisterRoutes(api, p.AppContext)

	registerManagerRoutes(api, p)
	for _, register := range featureRoutes {
		register(api, p)
	}

	return api
}

func SpecRoutes() []authz.PermissionRoute {
	return []authz.PermissionRoute{
		{Method: http.MethodGet, Path: openAPIPath + ".json", Access: authz.EndpointAccessPublic},
		{Method: http.MethodGet, Path: openAPIPath + "-3.0.json", Access: authz.EndpointAccessPublic},
		{Method: http.MethodGet, Path: openAPIPath + ".yaml", Access: authz.EndpointAccessPublic},
		{Method: http.MethodGet, Path: openAPIPath + "-3.0.yaml", Access: authz.EndpointAccessPublic},
		{Method: http.MethodGet, Path: schemasPath + "/:schema", Access: authz.EndpointAccessPublic},
	}
}

func SetupAPIForSpec() *authz.OperationRecorder {
	e := echo.New()
	return SetupAPI(SetupParams{
		Echo:       e,
		Group:      e.Group("/api"),
		AppContext: handlerutil.NewActivityAppContext(context.Background()), //nolint:forbidigo // Schema discovery has no running request or application lifecycle.
		Config:     &config.Config{},
		Deps:       HandlerDeps{Health: healthInternal.New(&healthInternal.Service{})},
	})
}
