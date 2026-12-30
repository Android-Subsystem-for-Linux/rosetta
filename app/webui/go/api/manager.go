package api

import (
	"context"

	"github.com/danielgtaylor/huma/v2"
	"go.uber.org/fx"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/api/handlers"
	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	notificationInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/notification"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	searchInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/search"
	templateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/template"
)

type ManagerHandlerDeps struct {
	fx.In

	Environment  *environmentInternal.Module
	Auth         *authInternal.Module
	Template     *templateInternal.Module
	Notification *notificationInternal.Module
	Role         *roleInternal.Module
}

func registerManagerRoutes(api huma.API, p SetupParams) {
	p.ManagerDeps.Auth.RegisterRoutes(api)
	p.ManagerDeps.Role.RegisterRoutes(api)
	p.ManagerDeps.Environment.RegisterRoutes(api, p.Deps.Version.GetAppVersionInfo)
	p.ManagerDeps.Template.RegisterRoutes(api)
	searchInternal.RegisterRoutes(api, func(context.Context) int {
		return 1
	})
	p.ManagerDeps.Notification.RegisterRoutes(api)
	handlers.RegisterStream(handlers.StreamParams{
		API:                api,
		ActivityHandler:    p.Deps.Activity.Handler(),
		EnvironmentHandler: p.ManagerDeps.Environment.Handler(),
		EventService:       p.Deps.Event.Service(),
		VersionService:     p.Deps.Version,
		SystemService:      p.Deps.System.Service(),
	})
}
