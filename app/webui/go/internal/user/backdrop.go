package user

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"slices"

	"gorm.io/gorm"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
)

const BackdropMaxBytes = 10 << 20

var (
	ErrBackdropTooLarge    = common.Classify(common.ErrValidation, fmt.Errorf("background image must be %d MB or smaller", BackdropMaxBytes>>20))
	ErrBackdropUnsupported = common.Classify(common.ErrValidation, errors.New("unsupported image format: only PNG, JPEG and WebP are accepted"))
)

// UploadBackdrop stores the user's background image, replacing any previous upload.
func (s *UserService) UploadBackdrop(ctx context.Context, userID string, r io.Reader) error {
	// Read one byte past the limit so oversized files are rejected without buffering them fully.
	data, readErr := io.ReadAll(io.LimitReader(r, BackdropMaxBytes+1))
	if readErr != nil {
		return fmt.Errorf("failed to read background image: %w", readErr)
	}
	if len(data) > BackdropMaxBytes {
		return ErrBackdropTooLarge
	}
	mimeType := http.DetectContentType(data)
	if !slices.Contains([]string{"image/png", "image/jpeg", "image/webp"}, mimeType) {
		return ErrBackdropUnsupported
	}
	sum := sha256.Sum256(data)

	err := s.db.DB.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		if err := tx.Save(&UserBackdrop{UserID: userID, Data: data, MimeType: mimeType}).Error; err != nil {
			return fmt.Errorf("failed to save background image: %w", err)
		}
		if err := tx.Model(&User{}).Where("id = ?", userID).Update("backdrop_hash", hex.EncodeToString(sum[:8])).Error; err != nil {
			return fmt.Errorf("failed to update user background image hash: %w", err)
		}
		return nil
	})
	if err == nil {
		s.InvalidateUser(userID)
	}
	return err
}

func (s *UserService) DeleteBackdrop(ctx context.Context, userID string) error {
	err := s.db.DB.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		if err := tx.Where("user_id = ?", userID).Delete(&UserBackdrop{}).Error; err != nil {
			return fmt.Errorf("failed to delete background image: %w", err)
		}
		if err := tx.Model(&User{}).Where("id = ?", userID).Update("backdrop_hash", nil).Error; err != nil {
			return fmt.Errorf("failed to clear user background image hash: %w", err)
		}
		return nil
	})
	if err == nil {
		s.InvalidateUser(userID)
	}
	return err
}

// GetBackdrop returns the user's uploaded background image, or common.ErrNotFound when none is uploaded.
func (s *UserService) GetBackdrop(ctx context.Context, userID string) ([]byte, string, error) {
	var backdrop UserBackdrop
	if err := s.db.DB.WithContext(ctx).Where("user_id = ?", userID).First(&backdrop).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return nil, "", common.Classify(common.ErrNotFound, errors.New("no background image uploaded"))
		}
		return nil, "", fmt.Errorf("failed to load background image: %w", err)
	}
	return backdrop.Data, backdrop.MimeType, nil
}
