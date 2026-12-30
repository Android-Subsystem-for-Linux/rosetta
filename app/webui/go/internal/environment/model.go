package environment

import (
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
)

type (
	Environment struct {
		database.BaseModel

		LastSeen *time.Time `json:"lastSeen" gorm:"column:last_seen"`

		Name    string `json:"name" sortable:"true" unorm:"nfc" trim:"true"`
		ApiUrl  string `json:"apiUrl" gorm:"column:api_url" sortable:"true"`
		Status  string `json:"status" sortable:"true"`
		Enabled bool   `json:"enabled" sortable:"true"`
		Hidden  bool   `json:"hidden" gorm:"column:hidden;default:false"`
	}

	EnvironmentStatus string
)

const (
	EnvironmentStatusOnline  EnvironmentStatus = "online"
	EnvironmentStatusOffline EnvironmentStatus = "offline"
	EnvironmentStatusError   EnvironmentStatus = "error"
	EnvironmentStatusPending EnvironmentStatus = "pending"
)

func (Environment) TableName() string { return "environments" }
