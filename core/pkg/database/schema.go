// Package database applies the shared rosetta.db schema for the tables the
// Sentry writes. The same resource file is executed by the Supervisor's Room
// callback, so the table definitions exist in exactly one place.
package database

import (
	"context"
	"database/sql"
	"fmt"
	"strings"

	"github.com/LukeXeon/rosetta/core/assets"
)

// SchemaResource is the resource path shared with the Supervisor's APK assets.
const SchemaResource = "schema/shared.sql"

// Apply executes every statement of the shared schema. The statements are
// idempotent; it may run before or after Room has created the database.
func Apply(ctx context.Context, db *sql.DB, resources assets.Resources) error {
	text, err := resources.ReadFile(SchemaResource)
	if err != nil {
		return fmt.Errorf("database: schema resource: %w", err)
	}
	for _, statement := range statements(string(text)) {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			return fmt.Errorf("database: schema: %w", err)
		}
	}
	return nil
}

// statements drops "--" comment lines and splits on ";". The schema contains
// no string literals, so this matches the Kotlin reader exactly.
func statements(text string) []string {
	var kept []string
	for _, line := range strings.Split(text, "\n") {
		if !strings.HasPrefix(strings.TrimSpace(line), "--") {
			kept = append(kept, line)
		}
	}
	var result []string
	for _, statement := range strings.Split(strings.Join(kept, "\n"), ";") {
		if statement = strings.TrimSpace(statement); statement != "" {
			result = append(result, statement)
		}
	}
	return result
}
