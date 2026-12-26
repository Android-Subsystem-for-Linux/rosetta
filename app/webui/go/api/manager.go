package api

import (
	"context"

	"github.com/danielgtaylor/huma/v2"
	"go.uber.org/fx"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/api/handlers"
	apikeyInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/apikey"
	appimagesInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/appimages"
	authInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/auth"
	enrollmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/enrollment"
	environmentInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/environment"
	groupInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/group"
	notificationInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/notification"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	searchInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/search"
	templateInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/template"
	userInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/user"
	webhookInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/webhook"
)

type ManagerHandlerDeps struct {
	fx.In

	AppImages    *appimagesInternal.ApplicationImagesService
	User         *userInternal.Module
	Environment  *environmentInternal.Module
	Enrollment   *enrollmentInternal.Module
	Auth         *authInternal.Module
	Template     *templateInternal.Module
	Notification *notificationInternal.Module
	ApiKey       *apikeyInternal.Module
	Webhook      *webhookInternal.Module
	Role         *roleInternal.Module
	Group        *groupInternal.Module
}

func registerManagerRoutes(api huma.API, p SetupParams) {
	p.ManagerDeps.Auth.RegisterRoutes(api)
	p.ManagerDeps.ApiKey.RegisterRoutes(api)
	p.ManagerDeps.Role.RegisterRoutes(api)
	p.ManagerDeps.Group.RegisterRoutes(api)
	appimagesInternal.RegisterAppImages(api, p.ManagerDeps.AppImages)
	p.ManagerDeps.User.RegisterRoutes(api)
	p.ManagerDeps.Environment.RegisterRoutes(api, p.AppContext, p.Deps.Version.GetAppVersionInfo)
	p.ManagerDeps.Enrollment.RegisterRoutes(api, p.Config)
	p.ManagerDeps.Template.RegisterRoutes(api)
	searchInternal.RegisterRoutes(api, func(ctx context.Context) int {
		return p.Deps.Settings.Service().GetIntSetting(ctx, "allEnvironmentsLimit")
	})
	p.ManagerDeps.Notification.RegisterRoutes(api)
	p.ManagerDeps.Webhook.RegisterRoutes(api, p.AppContext)
	handlers.RegisterStream(handlers.StreamParams{
		API:                api,
		ActivityHandler:    p.Deps.Activity.Handler(),
		EnvironmentHandler: p.ManagerDeps.Environment.Handler(),
		EventService:       p.Deps.Event.Service(),
		VersionService:     p.Deps.Version,
		SystemService:      p.Deps.System.Service(),
	})
}
