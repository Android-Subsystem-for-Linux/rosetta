package policies

import (
	"context"
	"errors"

	"github.com/danielgtaylor/huma/v2"

	activityInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/activity"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/handlerutil"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	Handler struct {
		service           *Service
		activityService   *activityInternal.ActivityService
		appCtx            context.Context
		checkVolumeAccess func(ctx context.Context, envID, perm, volumeName string) error
	}

	GetVolumeBackupPolicyInput struct {
		EnvironmentID string `path:"id" doc:"Environment ID"`
		VolumeName    string `path:"volumeName" doc:"Volume name"`
	}

	UpdateVolumeBackupPolicyInput struct {
		EnvironmentID string                           `path:"id" doc:"Environment ID"`
		VolumeName    string                           `path:"volumeName" doc:"Volume name"`
		Body          types.UpdateVolumeBackupPolicies `doc:"Scheduled volume backup policies"`
	}
)

func NewHandler(
	service *Service,
	activityService *activityInternal.ActivityService,
	appCtx context.Context,
	checkVolumeAccess func(ctx context.Context, envID, perm, volumeName string) error,
) *Handler {
	return &Handler{service: service, activityService: activityService, appCtx: appCtx, checkVolumeAccess: checkVolumeAccess}
}

func (h *Handler) GetBackupPolicy(ctx context.Context, input *GetVolumeBackupPolicyInput) (*handlerutil.Out[types.VolumeBackupPolicyCollection], error) {
	if input.EnvironmentID != "0" {
		return nil, huma.Error404NotFound("Environment not found")
	}
	if h.checkVolumeAccess != nil {
		if err := h.checkVolumeAccess(ctx, input.EnvironmentID, authz.PermVolumesRead, input.VolumeName); err != nil {
			return nil, err
		}
	}

	policies, err := h.service.GetBackupPolicies(ctx, input.VolumeName)
	if err != nil {
		return nil, huma.Error500InternalServerError(err.Error())
	}
	return &handlerutil.Out[types.VolumeBackupPolicyCollection]{Body: types.ApiResponse[types.VolumeBackupPolicyCollection]{Success: true, Data: *policies}}, nil
}

func (h *Handler) UpdateBackupPolicy(ctx context.Context, input *UpdateVolumeBackupPolicyInput) (*handlerutil.Out[types.VolumeBackupPolicyCollection], error) {
	if input.EnvironmentID != "0" {
		return nil, huma.Error404NotFound("Environment not found")
	}
	if h.checkVolumeAccess != nil {
		if err := h.checkVolumeAccess(ctx, input.EnvironmentID, authz.PermVolumesBackup, input.VolumeName); err != nil {
			return nil, err
		}
	}
	user, _ := handlerutil.CurrentUserFromContext(ctx)
	var policies *types.VolumeBackupPolicyCollection
	runtimeCtx := activity.ActivityRuntimeContext(ctx, h.appCtx)
	_, err := activity.RunHandlerActivity(runtimeCtx, h.activityService, activity.HandlerOptions{
		EnvironmentID:  input.EnvironmentID,
		Type:           types.ActivityTypeResourceAction,
		ResourceType:   "volume_backup_policy",
		ResourceID:     input.VolumeName,
		ResourceName:   input.VolumeName,
		User:           user,
		Step:           "Saving backup policies",
		Message:        "Saving volume backup policies",
		SuccessMessage: "Volume backup policies saved successfully",
		Metadata: database.JSON{
			"action":      "update_volume_backup_policy",
			"policyCount": len(input.Body.Policies),
		},
	}, func(activityCtx context.Context) error {
		var updateErr error
		policies, updateErr = h.service.UpdateBackupPolicies(activityCtx, input.VolumeName, input.Body.Policies)
		return updateErr
	})
	if err != nil {
		if errors.Is(err, common.ErrValidation) {
			return nil, handlerutil.APIError(err)
		}
		return nil, huma.Error400BadRequest(err.Error())
	}
	return &handlerutil.Out[types.VolumeBackupPolicyCollection]{Body: types.ApiResponse[types.VolumeBackupPolicyCollection]{Success: true, Data: *policies}}, nil
}
