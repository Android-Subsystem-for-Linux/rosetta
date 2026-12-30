package user

import (
	"cmp"
	"context"
	"crypto/rand"
	"crypto/subtle"
	"encoding/base64"
	"errors"
	"fmt"
	"log/slog"
	"maps"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"golang.org/x/crypto/argon2"
	"gorm.io/gorm"
	"gorm.io/gorm/clause"

	kit "kit.getarcane.app"
	"kit.getarcane.app/acfs"
	"kit.getarcane.app/cache"
	kitfs "kit.getarcane.app/fs"
	"kit.getarcane.app/normalization"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	roleInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/role"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/authz"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/httpx"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/sqlite"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/validation"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	Argon2Params struct {
		memory      uint32
		iterations  uint32
		parallelism uint8
		saltLength  uint32
		keyLength   uint32
	}

	UserService struct {
		db           *database.DB
		roleService  *roleInternal.RoleService
		argon2Params *Argon2Params
		argon2Slots  chan struct{}
		userCache    *cache.Cache[string, User]
		cacheGen     atomic.Uint64
		cacheFillMu  sync.Mutex
	}

	UserServiceParams struct {
		DB          *database.DB
		RoleService *roleInternal.RoleService
	}

	DefaultAdminOptions struct {
		Username      string
		Password      string
		DataDirectory string
	}

	ProfileUpdate struct {
		DisplayName       *string
		Email             *string
		Locale            *string
		FontSize          *int
		Preferences       *types.UserPreferences
		TimeFormat        types.TimeFormat
		UpdateDisplayName bool
		UpdateEmail       bool
		UpdateLocale      bool
		UpdateTimeFormat  bool
		UpdateFontSize    bool
	}
)

const InitialAdminPasswordFile = "initial-admin-password"

var (
	ErrUsernameTaken = errors.New("username already in use")
	ErrEmailTaken    = common.Classify(common.ErrConflict, errors.New("email already in use"))
)

func DefaultArgon2Params() *Argon2Params {
	memory := uint32(64 * 1024)
	if testing.Testing() {
		// Exercise real Argon2 hashes without allocating 64 MiB per fixture.
		memory = 1024
	}
	return &Argon2Params{
		memory:      memory,
		iterations:  3,
		parallelism: 2,
		saltLength:  16,
		keyLength:   32,
	}
}

func NewUserService(p UserServiceParams) *UserService {
	return &UserService{
		db:           p.DB,
		roleService:  p.RoleService,
		argon2Params: DefaultArgon2Params(),
		argon2Slots:  make(chan struct{}, 4),
		userCache: &cache.Cache[string, User]{
			Capacity:        1024,
			TTL:             5 * time.Minute,
			JanitorInterval: time.Minute,
		},
	}
}

func (s *UserService) Stop() {
	s.userCache.Close()
}

func (s *UserService) InvalidateUser(userID string) {
	if strings.TrimSpace(userID) == "" {
		return
	}
	s.cacheFillMu.Lock()
	defer s.cacheFillMu.Unlock()
	s.cacheGen.Add(1)
	s.userCache.Delete(userID)
}

func (s *UserService) cacheUser(gen uint64, u User) {
	s.cacheFillMu.Lock()
	defer s.cacheFillMu.Unlock()
	if s.cacheGen.Load() == gen {
		s.userCache.Set(cache.Entry[string, User]{
			Key:   u.ID,
			Value: cloneUser(u),
		})
	}
}

func (s *UserService) HashPassword(ctx context.Context, password string) (string, error) {
	salt := make([]byte, s.argon2Params.saltLength)
	_, err := rand.Read(salt)
	if err != nil {
		return "", err
	}

	select {
	case s.argon2Slots <- struct{}{}:
	case <-ctx.Done():
		return "", ctx.Err()
	}
	hash := argon2.IDKey([]byte(password), salt, s.argon2Params.iterations, s.argon2Params.memory, s.argon2Params.parallelism, s.argon2Params.keyLength)
	<-s.argon2Slots

	b64Salt := base64.RawStdEncoding.EncodeToString(salt)
	b64Hash := base64.RawStdEncoding.EncodeToString(hash)

	return fmt.Sprintf("$argon2id$v=%d$m=%d,t=%d,p=%d$%s$%s", argon2.Version, s.argon2Params.memory, s.argon2Params.iterations, s.argon2Params.parallelism, b64Salt, b64Hash), nil
}

func (s *UserService) ValidatePassword(ctx context.Context, encodedHash, password string) error {
	parts := strings.Split(encodedHash, "$")
	if len(parts) != 6 {
		return errors.New("invalid hash format")
	}

	var version int
	if _, err := fmt.Sscanf(parts[2], "v=%d", &version); err != nil {
		return err
	}
	if version != argon2.Version {
		return errors.New("incompatible version of argon2")
	}

	var memory, iterations uint32
	var parallelism uint8
	if _, err := fmt.Sscanf(parts[3], "m=%d,t=%d,p=%d", &memory, &iterations, &parallelism); err != nil {
		return err
	}

	salt, err := base64.RawStdEncoding.DecodeString(parts[4])
	if err != nil {
		return err
	}

	decodedHash, err := base64.RawStdEncoding.DecodeString(parts[5])
	if err != nil {
		return err
	}

	hashLen := len(decodedHash)
	if hashLen < 0 || hashLen > 0x7fffffff {
		return errors.New("invalid hash length")
	}

	select {
	case s.argon2Slots <- struct{}{}:
	case <-ctx.Done():
		return ctx.Err()
	}
	comparisonHash := argon2.IDKey([]byte(password), salt, iterations, memory, parallelism, uint32(hashLen))
	<-s.argon2Slots

	if subtle.ConstantTimeCompare(comparisonHash, decodedHash) != 1 {
		return errors.New("invalid password")
	}

	return nil
}

func (s *UserService) GetUserByUsername(ctx context.Context, username string) (*User, error) {
	return sqlite.FirstWhere[User](ctx, s.db.DB, common.ErrUserNotFound, "username = ?", username)
}

func (s *UserService) GetUserByID(ctx context.Context, id string) (*User, error) {
	if parent, ok := ctx.Value(httpx.EnvironmentParentUserKey{}).(*User); ok && parent.ID == id {
		return new(*parent), nil
	}
	return sqlite.FirstWhere[User](ctx, s.db.DB, common.ErrUserNotFound, "id = ?", id)
}

func (s *UserService) GetUser(ctx context.Context, userID string) (*User, error) {
	slog.DebugContext(ctx, "GetUser called", "userId", userID)
	if cached, ok, _ := s.userCache.Get(userID); ok {
		return new(cloneUser(cached)), nil
	}
	gen := s.cacheGen.Load()
	var userRecord User
	if err := s.db.DB.WithContext(ctx).Where("id = ?", userID).First(&userRecord).Error; err != nil {
		return nil, err
	}
	s.cacheUser(gen, userRecord)
	return &userRecord, nil
}

// UpdateProfile applies submitted profile fields and merges preferences against the locked DB row.
func (s *UserService) UpdateProfile(ctx context.Context, userID string, patch ProfileUpdate) (*User, error) {
	var updated User
	err := s.db.DB.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		var current User
		if err := tx.Clauses(clause.Locking{Strength: "UPDATE"}).Where("id = ?", userID).First(&current).Error; err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return common.ErrUserNotFound
			}
			return fmt.Errorf("failed to load user: %w", err)
		}
		preferences := current.Preferences
		if patch.Preferences != nil {
			preferences = mergeUserPreferences(current.Preferences, *patch.Preferences)
		}
		localUser := &User{
			BaseModel:   current.BaseModel,
			Username:    current.Username,
			DisplayName: kit.Ternary(patch.UpdateDisplayName, patch.DisplayName, current.DisplayName),
			Email:       kit.Ternary(patch.UpdateEmail, patch.Email, current.Email),
			Locale:      kit.Ternary(patch.UpdateLocale, patch.Locale, current.Locale),
			TimeFormat:  kit.Ternary(patch.UpdateTimeFormat, patch.TimeFormat, current.TimeFormat),
			FontSize:    kit.Ternary(patch.UpdateFontSize, patch.FontSize, current.FontSize),
			Preferences: preferences,
		}
		if err := normalization.Normalize(localUser); err != nil {
			return err
		}
		if err := validateUserPreferences(&localUser.Preferences); err != nil {
			return err
		}
		trimmedEmail := strings.TrimSpace(kit.FromPtr(localUser.Email))
		if strings.EqualFold(kit.FromPtr(current.Email), trimmedEmail) {
			localUser.Email = kit.Ternary(trimmedEmail == "", nil, &trimmedEmail)
		} else {
			email, normalizeErr := normalizeOptionalEmail(localUser.Email)
			if normalizeErr != nil {
				return normalizeErr
			}
			localUser.Email = email
			if ensureErr := ensureEmailAvailable(tx, userID, localUser.Email); ensureErr != nil {
				return ensureErr
			}
		}
		if updateErr := tx.Model(&User{}).
			Where("id = ?", userID).
			Select("username", "display_name", "email", "locale", "time_format", "font_size", "preferences", "updated_at").
			Updates(&User{
				BaseModel: database.BaseModel{
					UpdatedAt: new(time.Now()),
				},
				Username:    localUser.Username,
				DisplayName: localUser.DisplayName,
				Email:       localUser.Email,
				Locale:      localUser.Locale,
				TimeFormat:  localUser.TimeFormat,
				FontSize:    localUser.FontSize,
				Preferences: localUser.Preferences,
			}).Error; updateErr != nil {
			if database.IsDuplicateKeyError(tx, updateErr) {
				return ErrUsernameTaken
			}
			return fmt.Errorf("failed to update user: %w", updateErr)
		}
		if reloadErr := tx.Where("id = ?", userID).First(&updated).Error; reloadErr != nil {
			return fmt.Errorf("failed to reload user: %w", reloadErr)
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	s.InvalidateUser(updated.ID)
	return &updated, nil
}

func normalizeOptionalEmail(email *string) (*string, error) {
	trimmedEmail := strings.TrimSpace(kit.FromPtr(email))
	if trimmedEmail == "" {
		return nil, nil
	}
	if !validation.IsValidUserEmail(trimmedEmail) {
		return nil, common.Classify(common.ErrValidation, &types.FieldError{Field: "email", Err: errors.New("email must be a valid email address")})
	}
	return &trimmedEmail, nil
}

func ensureEmailAvailable(tx *gorm.DB, userID string, email *string) error {
	if kit.FromPtr(email) == "" {
		return nil
	}
	var ids []string
	if err := tx.Model(&User{}).
		Where("LOWER(email) = LOWER(?) AND id <> ?", *email, userID).
		Limit(1).
		Pluck("id", &ids).Error; err != nil {
		return fmt.Errorf("failed to check email availability: %w", err)
	}
	return kit.Ternary[error](len(ids) > 0, ErrEmailTaken, nil)
}

func (s *UserService) CreateDefaultAdmin(ctx context.Context, opts DefaultAdminOptions) error {
	var count int64
	if err := s.db.WithContext(ctx).Model(&User{}).Count(&count).Error; err != nil {
		return fmt.Errorf("failed to count users: %w", err)
	}
	if count > 0 {
		admins, err := s.roleService.CountGlobalAdmins(ctx, s.db.DB, "")
		if err != nil {
			return fmt.Errorf("failed to count global admins: %w", err)
		}
		if admins > 0 {
			return nil
		}
	}

	var adminUserID string
	err := s.db.DB.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		var userCount int64
		if err := tx.Model(&User{}).Count(&userCount).Error; err != nil {
			return fmt.Errorf("failed to count users: %w", err)
		}

		if userCount == 0 {
			password := cmp.Or(opts.Password, rand.Text())
			if opts.Password == "" {
				if err := writeInitialAdminPassword(ctx, opts.DataDirectory, password); err != nil {
					return err
				}
			}
			hashedPassword, err := s.HashPassword(ctx, password)
			if err != nil {
				return fmt.Errorf("failed to hash default admin password: %w", err)
			}
			email := "admin@localhost"
			displayName := "Rosetta Admin"
			userModel := &User{
				Username:               opts.Username,
				Email:                  new(email),
				DisplayName:            new(displayName),
				PasswordHash:           hashedPassword,
				RequiresPasswordChange: opts.Password == "",
			}
			if createAdminUserErr := tx.Create(userModel).Error; createAdminUserErr != nil {
				return fmt.Errorf("failed to create default admin user: %w", createAdminUserErr)
			}
			adminUserID = userModel.ID
			slog.InfoContext(ctx, "Default admin user created", "username", opts.Username)
			return nil
		}

		// Users exist but no global admin does (recovery only).
		var existing User
		err := tx.Where("username = ?", opts.Username).First(&existing).Error
		if err != nil {
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return nil
			}
			return fmt.Errorf("failed to look up default admin user: %w", err)
		}
		adminUserID = existing.ID
		return nil
	})
	if err != nil {
		return err
	}

	if adminUserID == "" {
		return nil
	}
	return s.grantDefaultAdminRole(ctx, adminUserID)
}

func writeInitialAdminPassword(ctx context.Context, dataDirectory, password string) error {
	absolute, err := filepath.Abs(dataDirectory)
	if err != nil {
		return fmt.Errorf("failed to resolve the data directory: %w", err)
	}
	if mkdirAllErr := (acfs.Host{}).MkdirAll(ctx, absolute, kitfs.DirPerm); mkdirAllErr != nil {
		return fmt.Errorf("failed to create the data directory: %w", mkdirAllErr)
	}
	if writeErr := (acfs.Root{Path: absolute}).Write(ctx, "/"+InitialAdminPasswordFile, []byte(password+"\n"), acfs.WriteOptions{Mode: 0o600}); writeErr != nil {
		return fmt.Errorf("failed to write the generated default admin password: %w", writeErr)
	}
	return nil
}

func (s *UserService) grantDefaultAdminRole(ctx context.Context, adminUserID string) error {
	assignments, err := s.roleService.ListUserAssignments(ctx, adminUserID)
	if err != nil {
		return fmt.Errorf("failed to list default admin assignments: %w", err)
	}
	for _, a := range assignments {
		if a.RoleID == authz.BuiltInRoleAdmin && a.EnvironmentID == nil {
			return nil
		}
	}
	manual := make([]roleInternal.UserRoleAssignment, 0, len(assignments)+1)
	for _, a := range assignments {
		if a.Source == roleInternal.RoleAssignmentSourceManual {
			manual = append(manual, roleInternal.UserRoleAssignment{RoleID: a.RoleID, EnvironmentID: a.EnvironmentID})
		}
	}
	manual = append(manual, roleInternal.UserRoleAssignment{
		RoleID:        authz.BuiltInRoleAdmin,
		EnvironmentID: nil,
	})
	if setUserAssignmentsErr := s.roleService.ReplaceUserAssignments(ctx, adminUserID, roleInternal.RoleAssignmentSourceManual, manual); setUserAssignmentsErr != nil {
		return fmt.Errorf("failed to grant default admin global role: %w", setUserAssignmentsErr)
	}
	slog.InfoContext(ctx, "Default admin granted global Admin role assignment", "userId", adminUserID)
	return nil
}

func (s *UserService) ToUserResponseDto(ctx context.Context, u User) (types.User, error) {
	dto := s.toUserResponseDto(ctx, u)
	if dto.IsGlobalAdmin {
		remaining, err := s.roleService.CountGlobalAdmins(ctx, s.db.DB, u.ID)
		if err != nil {
			return types.User{}, fmt.Errorf("failed to check whether user can be deleted: %w", err)
		}
		dto.CanDelete = remaining > 0
	}
	return dto, nil
}

func (s *UserService) toUserResponseDto(ctx context.Context, u User) types.User {
	dto := types.User{
		ID:                     u.ID,
		Username:               u.Username,
		DisplayName:            u.DisplayName,
		Email:                  u.Email,
		CanDelete:              true,
		Locale:                 u.Locale,
		TimeFormat:             u.TimeFormat,
		FontSize:               u.FontSize,
		Preferences:            u.Preferences,
		RequiresPasswordChange: u.RequiresPasswordChange,
		Disabled:               u.Disabled,
		CreatedAt:              u.CreatedAt.Format("2006-01-02T15:04:05.999999Z"),
		UpdatedAt:              u.UpdatedAt.Format("2006-01-02T15:04:05.999999Z"),
		RoleAssignments:        []types.RoleAssignmentSummary{},
		PermissionsByEnv:       map[string][]string{},
	}
	if u.LastLogin != nil {
		lastLogin := u.LastLogin.Format("2006-01-02T15:04:05.999999Z")
		dto.LastLogin = &lastLogin
	}
	if u.BackdropHash != nil {
		// The content hash makes the URL change on every upload, so it can be cached as immutable.
		dto.BackdropURL = new("/api/auth/me/backdrop?v=" + *u.BackdropHash)
	}
	if rows, err := s.roleService.ListUserAssignments(ctx, u.ID); err == nil {
		dto.RoleAssignments = make([]types.RoleAssignmentSummary, len(rows))
		for i, r := range rows {
			var roleName string
			if r.Role != nil {
				roleName = r.Role.Name
			}
			dto.RoleAssignments[i] = types.RoleAssignmentSummary{
				RoleID:        r.RoleID,
				RoleName:      roleName,
				EnvironmentID: r.EnvironmentID,
				ResourceType:  r.ResourceType,
				ResourceID:    r.ResourceID,
				Source:        r.Source,
			}
		}
	}
	if ps, err := s.roleService.ResolvePermissions(ctx, u.ID); err == nil && ps != nil {
		dto.IsGlobalAdmin = ps.IsGlobalAdmin()
		dto.PermissionsByEnv = permissionSetToMap(ps)
		dto.ResourcePermissions = resourcePermissionsToMap(ps)
	}
	return dto
}

func resourcePermissionsToMap(ps *authz.PermissionSet) map[string][]types.ResourceGrant {
	if ps == nil || len(ps.PerResource) == 0 {
		return nil
	}
	out := make(map[string][]types.ResourceGrant, len(ps.PerResource))
	for envID, resources := range ps.PerResource {
		grants := make([]types.ResourceGrant, 0, len(resources))
		for key, perms := range resources {
			list := slices.Collect(maps.Keys(perms))
			slices.Sort(list)
			grants = append(grants, types.ResourceGrant{ //exhaustruct:enforce
				Type:        key.Type,
				ID:          key.ID,
				Permissions: list,
			})
		}
		if len(grants) > 0 {
			out[envID] = grants
		}
	}
	if len(out) == 0 {
		return nil
	}
	return out
}

func permissionSetToMap(ps *authz.PermissionSet) map[string][]string {
	out := map[string][]string{}
	if ps == nil {
		return out
	}
	if ps.Sudo {
		out["global"] = []string{"*"}
		return out
	}
	if len(ps.Global) > 0 {
		globals := slices.Collect(maps.Keys(ps.Global))
		out["global"] = globals
	}
	for envID, perms := range ps.PerEnv {
		list := slices.Collect(maps.Keys(perms))
		out[envID] = list
	}
	return out
}
