package validation

import (
	"fmt"
	"net/http"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/common"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

func ValidateCredentialTargetChange(
	targetName string,
	currentTarget string,
	nextTarget *string,
	normalize func(string) string,
	storedCredentials map[string]bool,
	updatedCredentials map[string]bool,
) error {
	if nextTarget == nil {
		return nil
	}
	if strings.TrimSpace(*nextTarget) == "" {
		return nil
	}

	if normalize == nil {
		normalize = func(value string) string { return value }
	}
	if normalize(currentTarget) == normalize(*nextTarget) {
		return nil
	}

	missingFields := make([]string, 0, len(storedCredentials))
	for field, stored := range storedCredentials {
		if stored && !updatedCredentials[field] {
			missingFields = append(missingFields, field)
		}
	}
	if len(missingFields) == 0 {
		return nil
	}

	slices.Sort(missingFields)
	if len(missingFields) == 1 {
		//nolint:staticcheck // Preserve the existing error message.
		return common.Classify(common.ErrValidation,
			&types.FieldError{
				Field: missingFields[0],
				Err: fmt.Errorf("Changing %s requires re-entering the %s",
					targetName,
					missingFields[0]),
			})
	}

	return common.NewAPIErrorWithDetails(
		fmt.Sprintf("Changing %s requires updating all stored credentials", targetName),
		common.APIErrorCodeValidationError,
		http.StatusBadRequest,
		map[string]any{"fields": missingFields},
	)
}
