package types

import (
	"time"
)

type (
	EnvironmentTest struct {
		Message *string `json:"message,omitempty"`
		Status  string  `json:"status"`
	}

	Environment struct {
		LastSeen *time.Time `json:"lastSeen,omitempty" readOnly:"true"`

		// Set only on the local environment; false means the manager never connects to its own Docker.
		LocalDockerEnabled *bool `json:"localDockerEnabled,omitempty" readOnly:"true"`

		ID      string `json:"id" readOnly:"true"`
		Name    string `json:"name,omitempty" unorm:"nfc" trim:"true"`
		ApiUrl  string `json:"apiUrl" readOnly:"true"`
		Status  string `json:"status" readOnly:"true"`
		Enabled bool   `json:"enabled" required:"false"`
	}

	EnvironmentStreamEvent struct {
		Timestamp    time.Time     `json:"timestamp"`
		Type         string        `json:"type"`
		Environments []Environment `json:"environments,omitempty"`
	}
)

const (
	LocalDockerEnvironmentID = "0"
)
