package role

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/v2"
	"errors"
	"fmt"
	"log/slog"
	"maps"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"gorm.io/gorm"
	"gorm.io/gorm/clause"

	kit "kit.getarcane.app"
	"kit.getarcane.app/cache"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	kvInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/kv"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	RoleService struct {
		db           *database.DB
		userCache    *cache.Cache[string, *authz.PermissionSet]
		cacheFillMu  sync.Mutex
		userCacheGen atomic.Uint64
	}
)

const (
	permissionCacheTTL             = 60 * time.Second
	legacyRoleBackfillCompletedKey = "migration.legacy_user_roles.v1.completed"
)

var PermissionsManifestETag = sync.OnceValue(func() string {
	encoded, err := json.Marshal(BuildPermissionsManifest())
	if err != nil {
		return ""
	}
	sum := sha256.Sum256(encoded)
	return hex.EncodeToString(sum[:8])
})

func NewRoleService(db *database.DB) *RoleService {
	return &RoleService{
		db: db,
		userCache: &cache.Cache[string, *authz.PermissionSet]{
			Capacity:        2048,
			TTL:             permissionCacheTTL,
			JanitorInterval: permissionCacheTTL,
		},
	}
}

func (s *RoleService) EnsureBuiltInRoles(ctx context.Context) error {
	builtIns := map[string]struct {
		name string
		desc string
		perm []string
	}{
		authz.BuiltInRoleAdmin:         {name: "Admin", desc: "Full administrative access", perm: authz.AllPermissions()},
		authz.BuiltInRoleEditor:        {name: "Editor", desc: "Read and write on Docker resources", perm: authz.BuiltInEditorPermissions()},
		authz.BuiltInRoleNoShellEditor: {name: "No-Shell Editor", desc: "Editor without interactive container shell access", perm: authz.BuiltInNoShellEditorPermissions()},
		authz.BuiltInRoleDeployer:      {name: "Deployer", desc: "Deploy and lifecycle containers and projects", perm: authz.BuiltInDeployerPermissions()},
		authz.BuiltInRoleMonitor:       {name: "Monitor", desc: "Observability-only access: logs, dashboards, events", perm: authz.BuiltInMonitorPermissions()},
		authz.BuiltInRoleViewer:        {name: "Viewer", desc: "Read-only access to all resources", perm: authz.BuiltInViewerPermissions()},
	}

	return s.db.DB.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		for id, spec := range builtIns {
			role := Role{
				ID:          id,
				Name:        spec.name,
				Description: new(spec.desc),
				Permissions: database.StringSlice(spec.perm),
				BuiltIn:     true,
			}
			if err := tx.Save(&role).Error; err != nil {
				return fmt.Errorf("failed to upsert built-in role %s: %w", id, err)
			}
		}
		return nil
	})
}

func (s *RoleService) BackfillLegacyRoleAssignments(ctx context.Context) error {
	migrator := s.db.WithContext(ctx).Migrator()
	if !migrator.HasColumn("users", "roles") {
		return nil
	}

	type legacyUser struct {
		ID    string `gorm:"column:id"`
		Roles string `gorm:"column:roles"`
	}

	var inserted int64
	err := s.db.DB.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		claimed, err := kvInternal.NewKVService(&database.DB{DB: tx}).CreateIfAbsent(ctx, legacyRoleBackfillCompletedKey, time.Now().UTC().Format(time.RFC3339))
		if err != nil {
			return fmt.Errorf("failed to claim legacy role backfill marker: %w", err)
		}
		if !claimed {
			return nil
		}
		var rows []legacyUser
		if loadLegacyUsersErr := tx.Table("users").Select("id, roles").
			Where("NOT EXISTS (SELECT 1 FROM user_role_assignments ura WHERE ura.user_id = users.id)").
			Scan(&rows).Error; loadLegacyUsersErr != nil {
			return fmt.Errorf("failed to read legacy users.roles for backfill: %w", loadLegacyUsersErr)
		}
		for _, u := range rows {
			roleID := kit.Ternary(legacyRolesContainsAdmin(u.Roles), authz.BuiltInRoleAdmin, authz.BuiltInRoleViewer)
			assignment := UserRoleAssignment{
				UserID: u.ID,
				RoleID: roleID,
				Source: RoleAssignmentSourceManual,
			}
			result := tx.Clauses(clause.OnConflict{DoNothing: true}).Create(&assignment)
			if result.Error != nil {
				return fmt.Errorf("failed to backfill assignment for user %s: %w", u.ID, result.Error)
			}
			inserted += result.RowsAffected
		}
		return nil
	})
	if err != nil {
		return err
	}
	if inserted > 0 {
		slog.InfoContext(ctx, "Backfilled legacy users.roles into user_role_assignments", "assignmentCount", inserted)
	}
	return nil
}

func legacyRolesContainsAdmin(raw string) bool {
	var roles []string
	if err := json.Unmarshal([]byte(raw), &roles); err != nil {
		return false
	}
	for _, r := range roles {
		if strings.EqualFold(strings.TrimSpace(r), "admin") {
			return true
		}
	}
	return false
}

func (s *RoleService) AssertGlobalAdminExists(ctx context.Context, tx *gorm.DB) error {
	count, err := s.CountGlobalAdmins(ctx, tx, "")
	if err != nil {
		return err
	}
	if count == 0 {
		return common.Classify(common.ErrNoGlobalAdminRemains, errors.New("At least one user must retain a global Admin role assignment")) //nolint:staticcheck // Preserve the existing error message.
	}
	return nil
}

func (s *RoleService) ListUserAssignments(ctx context.Context, userID string) ([]UserRoleAssignment, error) {
	var out []UserRoleAssignment
	if err := s.db.WithContext(ctx).
		Preload("Role").
		Where("user_id = ?", userID).
		Order("source ASC, role_id ASC").
		Find(&out).Error; err != nil {
		return nil, fmt.Errorf("failed to list user assignments: %w", err)
	}
	return out, nil
}

func (s *RoleService) ReplaceUserAssignments(ctx context.Context, userID, source string, desired []UserRoleAssignment) error {
	err := s.db.DB.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		if err := s.ReplaceUserAssignmentsInDB(ctx, tx, userID, source, desired); err != nil {
			return err
		}
		return s.AssertGlobalAdminExists(ctx, tx)
	})
	if err != nil {
		return err
	}
	s.InvalidateUser(userID)
	return nil
}

func (s *RoleService) ReplaceUserAssignmentsInDB(ctx context.Context, tx *gorm.DB, userID, source string, desired []UserRoleAssignment) error {
	seen := make(map[string]struct{}, len(desired))
	desired = slices.DeleteFunc(desired, func(a UserRoleAssignment) bool {
		key := a.RoleID + "\x00" + kit.FromPtr(a.EnvironmentID) + "\x00" + kit.FromPtr(a.ResourceType) + "\x00" + kit.FromPtr(a.ResourceID)
		if _, dup := seen[key]; dup {
			return true
		}
		seen[key] = struct{}{}
		return false
	})
	for i := range desired {
		desired[i].UserID = userID
		desired[i].Source = source
	}
	tx = tx.WithContext(ctx)
	var locked struct{ ID string }
	if err := tx.Table("users").
		Select("id").
		Clauses(clause.Locking{Strength: "UPDATE"}).
		Where("id = ?", userID).
		Take(&locked).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return common.ErrUserNotFound
		}
		return fmt.Errorf("failed to lock user for assignment update: %w", err)
	}
	if err := validateAssignmentsExist(tx, desired); err != nil {
		return err
	}
	if err := tx.Where("user_id = ? AND source = ?", userID, source).
		Delete(&UserRoleAssignment{}).Error; err != nil {
		return fmt.Errorf("failed to clear %s assignments: %w", source, err)
	}
	if len(desired) == 0 {
		return nil
	}
	if err := tx.Create(&desired).Error; err != nil {
		return fmt.Errorf("failed to insert %s assignments: %w", source, err)
	}
	return nil
}

func validateAssignmentsExist(tx *gorm.DB, desired []UserRoleAssignment) error {
	roleIDSet := make(map[string]struct{}, len(desired))
	envIDSet := make(map[string]struct{}, len(desired))
	for _, a := range desired {
		if err := ValidateResourceScope(a.EnvironmentID, a.ResourceType, a.ResourceID); err != nil {
			return err
		}
		roleIDSet[a.RoleID] = struct{}{}
		if a.EnvironmentID != nil {
			envIDSet[*a.EnvironmentID] = struct{}{}
		}
	}

	return ValidateRoleAndEnvIDsExist(tx, roleIDSet, envIDSet)
}

func ValidateRoleAndEnvIDsExist(tx *gorm.DB, roleIDSet, envIDSet map[string]struct{}) error {
	if err := VerifyIDsExist(tx.Model(&Role{}), roleIDSet, "role"); err != nil {
		return err
	}
	return VerifyIDsExist(tx.Table("environments"), envIDSet, "environment")
}

func ValidateResourceScope(environmentID, resourceType, resourceID *string) error {
	rt := strings.TrimSpace(kit.FromPtr(resourceType))
	rid := strings.TrimSpace(kit.FromPtr(resourceID))
	if rt == "" && rid == "" {
		return nil
	}
	if rt == "" || rid == "" {
		return common.Classify(common.ErrInvalidRoleAssignment, errors.New("invalid role assignment: resourceType and resourceId must both be set"))
	}
	if strings.TrimSpace(kit.FromPtr(environmentID)) == "" {
		return common.Classify(common.ErrInvalidRoleAssignment, errors.New("invalid role assignment: resource-scoped assignments require an environmentId"))
	}
	if !authz.IsKnownResourceType(rt) {
		return common.Classify(common.ErrInvalidRoleAssignment, fmt.Errorf("invalid role assignment: unknown resourceType %q", rt))
	}
	return nil
}

func VerifyIDsExist(query *gorm.DB, idSet map[string]struct{}, kind string) error {
	if len(idSet) == 0 {
		return nil
	}
	var found []string
	if err := query.Where("id IN ?", slices.Collect(maps.Keys(idSet))).Pluck("id", &found).Error; err != nil {
		return fmt.Errorf("failed to verify %s ids: %w", kind, err)
	}
	foundSet := make(map[string]struct{}, len(found))
	for _, id := range found {
		foundSet[id] = struct{}{}
	}
	for id := range idSet {
		if _, ok := foundSet[id]; !ok {
			return common.Classify(common.ErrInvalidRoleAssignment, fmt.Errorf("invalid role assignment: %s %q does not exist", kind, id))
		}
	}
	return nil
}

func (s *RoleService) CountGlobalAdmins(ctx context.Context, tx *gorm.DB, excludedUserID string) (int, error) {
	type globalPermissionRow struct {
		UserID      string `gorm:"column:user_id"`
		Permissions string `gorm:"column:permissions"`
	}

	var rows []globalPermissionRow
	query := tx.WithContext(ctx).
		Table("users AS u").
		Select("u.id AS user_id, r.permissions AS permissions").
		Joins("INNER JOIN user_role_assignments ura ON ura.user_id = u.id AND ura.environment_id IS NULL").
		Joins("INNER JOIN roles r ON r.id = ura.role_id").
		Where("u.is_service_account = ? AND u.disabled = ?", false, false)
	if strings.TrimSpace(excludedUserID) != "" {
		query = query.Where("u.id <> ?", excludedUserID)
	}
	if err := query.Scan(&rows).Error; err != nil {
		return 0, fmt.Errorf("failed to list global role permissions for admin count: %w", err)
	}

	permissionsByUser := make(map[string]*authz.PermissionSet, len(rows))
	for _, r := range rows {
		ps := permissionsByUser[r.UserID]
		if ps == nil {
			ps = authz.NewPermissionSet()
			permissionsByUser[r.UserID] = ps
		}
		perms, err := decodePermissionsJSON(r.Permissions)
		if err != nil {
			return 0, fmt.Errorf("failed to decode role permissions: %w", err)
		}
		ps.AddGlobal(perms...)
	}

	count := 0
	for _, ps := range permissionsByUser {
		if ps.IsGlobalAdmin() {
			count++
		}
	}
	return count, nil
}

func (s *RoleService) ResolvePermissions(ctx context.Context, userID string) (*authz.PermissionSet, error) {
	if userID == "" {
		return authz.NewPermissionSet(), nil
	}
	if ps, ok, _ := s.userCache.Get(userID); ok {
		return ps, nil
	}
	gen := s.userCacheGen.Load()
	ps, err := s.ResolveUserPermissionsInDB(ctx, s.db.WithContext(ctx), userID)
	if err != nil {
		return nil, err
	}
	s.cacheFillMu.Lock()
	if s.userCacheGen.Load() == gen {
		s.userCache.Set(cache.Entry[string, *authz.PermissionSet]{
			Key:   userID,
			Value: ps,
		})
	}
	s.cacheFillMu.Unlock()
	return ps, nil
}

func (s *RoleService) ResolveUserPermissionsInDB(_ context.Context, tx *gorm.DB, userID string) (*authz.PermissionSet, error) {
	// Scan permissions as a raw string; GORM cannot wire StringSlice on anonymous structs.
	type row struct {
		EnvironmentID *string `gorm:"column:environment_id"`
		ResourceType  *string `gorm:"column:resource_type"`
		ResourceID    *string `gorm:"column:resource_id"`
		Permissions   string  `gorm:"column:permissions"`
	}
	var rows []row
	if err := tx.Table("user_role_assignments AS ura").
		Select("r.permissions AS permissions, ura.environment_id AS environment_id, ura.resource_type AS resource_type, ura.resource_id AS resource_id").
		Joins("INNER JOIN roles r ON r.id = ura.role_id").
		Where("ura.user_id = ?", userID).
		Scan(&rows).Error; err != nil {
		return nil, fmt.Errorf("failed to resolve user permissions: %w", err)
	}
	ps := authz.NewPermissionSet()
	for _, r := range rows {
		perms, err := decodePermissionsJSON(r.Permissions)
		if err != nil {
			return nil, fmt.Errorf("failed to decode role permissions: %w", err)
		}
		switch {
		case r.EnvironmentID != nil && r.ResourceType != nil && r.ResourceID != nil && *r.ResourceType != "" && *r.ResourceID != "":
			ps.AddResource(*r.EnvironmentID, *r.ResourceType, *r.ResourceID, perms...)
		case r.EnvironmentID != nil:
			ps.AddEnv(*r.EnvironmentID, perms...)
		default:
			ps.AddGlobal(perms...)
		}
	}
	return ps, nil
}

func decodePermissionsJSON(raw string) ([]string, error) {
	if raw == "" || raw == "[]" {
		return nil, nil
	}
	var out []string
	if err := json.Unmarshal([]byte(raw), &out); err != nil {
		return nil, err
	}
	return out, nil
}

func (s *RoleService) ResolveExecutionPermissions(ctx context.Context, userID string) (*authz.PermissionSet, error) {
	if userID == "" {
		return nil, errors.New("requesting user unavailable")
	}
	db := s.db.WithContext(ctx)
	var user struct{ ID string }
	if err := db.Table("users").Select("id").Where("id = ?", userID).Take(&user).Error; err != nil {
		return nil, fmt.Errorf("failed to load requesting user: %w", err)
	}
	return s.ResolveUserPermissionsInDB(ctx, db, userID)
}

func (s *RoleService) InvalidateUser(userID string) {
	s.cacheFillMu.Lock()
	defer s.cacheFillMu.Unlock()
	s.userCacheGen.Add(1)
	s.userCache.Delete(userID)
}

func (s *RoleService) Stop() {
	s.userCache.Close()
}

func BuildPermissionsManifest() types.PermissionsManifest {
	catalog := authz.PermissionCatalog()
	resources := make([]types.PermissionResource, len(catalog))
	for i, resource := range catalog {
		actions := make([]types.PermissionAction, len(resource.Actions))
		for j, action := range resource.Actions {
			actions[j] = types.PermissionAction{
				Key:         action.Key,
				Permission:  action.Permission,
				Label:       action.Label,
				Description: action.Description,
				Requires: slices.DeleteFunc(authz.ExpandPermissions([]string{action.Permission}), func(permission string) bool {
					return permission == action.Permission
				}),
			}
		}
		resources[i] = types.PermissionResource{
			Key:         resource.Key,
			Label:       resource.Label,
			Description: resource.Description,
			Scope:       resource.Scope,
			Actions:     actions,
		}
	}
	return types.PermissionsManifest{
		Resources:      resources,
		AccessSurfaces: buildAccessSurfaceManifest(),
		Presets: []types.PermissionPreset{
			{
				Key:         "editor",
				Label:       "All permissions (non-admin)",
				Description: "Matches the built-in Editor permission set.",
				Permissions: authz.BuiltInEditorPermissions(),
			},
			{
				Key:         "global-admin",
				Label:       "Global Admin",
				Description: "Select every permission in the manifest.",
				Permissions: authz.AllPermissions(),
			},
		},
	}
}

func buildAccessSurfaceManifest() []types.AccessSurface {
	surfaces := authz.AccessSurfaces()
	out := make([]types.AccessSurface, len(surfaces))
	for i, surface := range surfaces {
		out[i] = types.AccessSurface{
			ID:            surface.ID,
			Kind:          surface.Kind,
			URL:           surface.URL,
			Label:         surface.Label,
			AccessMode:    surface.AccessMode,
			MatchMode:     surface.MatchMode,
			ScopeMode:     surface.ScopeMode,
			Permissions:   append([]string(nil), surface.Permissions...),
			Children:      append([]string(nil), surface.Children...),
			FallbackOrder: surface.FallbackOrder,
		}
	}
	return out
}
