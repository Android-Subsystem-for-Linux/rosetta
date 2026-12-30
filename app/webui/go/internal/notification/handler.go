package notification

import (
	"context"
	"net/http"

	"github.com/danielgtaylor/huma/v2"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/notification/children/templates"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/notifications"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	NotificationHandler struct {
		notificationService *NotificationService
	}

	GetAllNotificationSettingsOutput struct {
		Body []types.NotificationSettings
	}

	GetNotificationSettingsInput struct {
		Provider string `path:"provider" doc:"Provider"`
	}

	GetNotificationSettingsOutput struct {
		Body types.NotificationSettings
	}

	CreateOrUpdateNotificationSettingsInput struct {
		types.Create[types.NotificationSettings]
	}

	CreateOrUpdateNotificationSettingsOutput struct {
		Body types.NotificationSettings
	}

	DeleteNotificationSettingsInput struct {
		Provider string `path:"provider" doc:"Provider"`
	}

	NotificationSettingsActionInput struct {
		Provider string `path:"provider" doc:"Provider"`
		Action   string `query:"action" required:"true" enum:"test" doc:"Notification settings action"`
		Type     string `query:"type" default:"simple"`
	}

	PreviewEmailTemplateInput struct {
		Body types.EmailTemplatePreviewRequest
	}
)

func toNotificationSettingsDTO(setting NotificationSettings) types.NotificationSettings {
	//exhaustruct:enforce
	return types.NotificationSettings{
		ID:       setting.ID,
		Provider: types.NotificationProvider(setting.Provider),
		Enabled:  setting.Enabled,
		Config:   types.JsonObject(RedactNotificationConfigCredentials(setting.Provider, setting.Config)),
	}
}

func (h *NotificationHandler) GetAllNotificationSettings(ctx context.Context, _ *struct{}) (*GetAllNotificationSettingsOutput, error) {
	settings, err := h.notificationService.GetAllSettings(ctx)
	if err != nil {
		return nil, huma.Error500InternalServerError("Failed to list notification settings: " + err.Error())
	}

	responses := make([]types.NotificationSettings, len(settings))
	for i, setting := range settings {
		responses[i] = toNotificationSettingsDTO(setting)
	}

	return &GetAllNotificationSettingsOutput{Body: responses}, nil
}

func (h *NotificationHandler) GetNotificationSettings(ctx context.Context, input *GetNotificationSettingsInput) (*GetNotificationSettingsOutput, error) {
	provider := notifications.NotificationProvider(input.Provider)

	settings, err := h.notificationService.GetSettingsByProvider(ctx, provider)
	if err != nil {
		return nil, huma.Error404NotFound("Settings not found")
	}

	return &GetNotificationSettingsOutput{Body: toNotificationSettingsDTO(*settings)}, nil
}

func (h *NotificationHandler) CreateOrUpdateNotificationSettings(ctx context.Context, input *CreateOrUpdateNotificationSettingsInput) (*CreateOrUpdateNotificationSettingsOutput, error) {
	provider := notifications.NotificationProvider(input.Body.Provider)
	if !notifications.IsValidNotificationProvider(provider) {
		return nil, huma.Error400BadRequest("invalid provider")
	}

	settings, err := h.notificationService.CreateOrUpdateSettings(
		ctx,
		provider,
		input.Body.Enabled,
		database.JSON(input.Body.Config),
	)
	if err != nil {
		apiErr := common.ToAPIError(err)
		if apiErr.HTTPStatus() == http.StatusInternalServerError {
			return nil, huma.Error500InternalServerError("Failed to update notification settings")
		}
		return nil, handlerutil.APIError(err)
	}

	return &CreateOrUpdateNotificationSettingsOutput{Body: toNotificationSettingsDTO(*settings)}, nil
}

func (h *NotificationHandler) DeleteNotificationSettings(ctx context.Context, input *DeleteNotificationSettingsInput) (*handlerutil.Out[types.MessageResponse], error) {
	provider := notifications.NotificationProvider(input.Provider)

	if err := h.notificationService.DeleteSettings(ctx, provider); err != nil {
		return nil, huma.Error500InternalServerError("Failed to delete notification settings: " + err.Error())
	}

	return handlerutil.MessageOutput("Settings deleted successfully", ""), nil
}

func (h *NotificationHandler) TestNotification(ctx context.Context, input *NotificationSettingsActionInput) (*handlerutil.Out[types.NotificationTestResponse], error) {
	provider := notifications.NotificationProvider(input.Provider)

	warning, err := h.notificationService.TestNotification(ctx, provider, input.Type)
	if err != nil {
		apiErr := common.ToAPIError(err)
		return nil, huma.NewError(apiErr.HTTPStatus(), "Failed to send test notification: "+apiErr.Message)
	}

	//exhaustruct:enforce
	return handlerutil.OK(types.NotificationTestResponse{
		Message: "Test notification sent successfully",
		Warning: warning,
	}), nil
}

func (h *NotificationHandler) GetDefaultEmailTemplate(_ context.Context, _ *struct{}) (*handlerutil.Out[types.EmailTemplate], error) {
	return handlerutil.OK(templates.DefaultEmailTemplate()), nil
}

func (h *NotificationHandler) PreviewEmailTemplate(ctx context.Context, input *PreviewEmailTemplateInput) (*handlerutil.Out[types.EmailTemplatePreview], error) {
	subject, html, err := h.notificationService.PreviewEmailTemplate(ctx, input.Body.EmailTemplate, input.Body.Type)
	if err != nil {
		return nil, handlerutil.APIError(err)
	}
	//exhaustruct:enforce
	return handlerutil.OK(types.EmailTemplatePreview{Subject: subject, HTML: html}), nil
}
