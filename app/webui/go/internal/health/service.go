package health

import (
	"context"
	"fmt"
	"time"

	mobyClient "github.com/moby/moby/client"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/database"
	dockerInternal "github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/internal/docker"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/francis"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/types"
)

type (
	Service struct {
		db       *database.DB
		docker   *dockerInternal.DockerClientService
		shutdown <-chan struct{}
	}
)

const (
	readyStatus    = "ready"
	notReadyStatus = "not_ready"
	checkOK        = "ok"
	checkDisabled  = "disabled"
	checkTimeout   = 2 * time.Second
)

func NewService(db *database.DB, dockerService *dockerInternal.DockerClientService, actors *francis.Runtime) *Service {
	return &Service{
		db:       db,
		docker:   dockerService,
		shutdown: actors.Done(),
	}
}

func (s *Service) Ready(ctx context.Context) types.ReadinessResponse {
	select {
	case <-s.shutdown:
		return types.ReadinessResponse{
			Status: notReadyStatus,
			Checks: map[string]string{"shutdown": "in progress"},
		}
	default:
	}

	checks := map[string]string{
		"database": func() string {
			sqlDB, err := s.db.DB.DB()
			if err != nil {
				return fmt.Sprintf("get database handle: %v", err)
			}
			pingCtx, cancel := context.WithTimeout(ctx, checkTimeout)
			defer cancel()
			if pingErr := sqlDB.PingContext(pingCtx); pingErr != nil {
				return pingErr.Error()
			}
			return checkOK
		}(),
		"docker": func() string {
			if !s.docker.LocalDockerEnabled() {
				return checkDisabled
			}
			pingCtx, cancel := context.WithTimeout(ctx, checkTimeout)
			defer cancel()
			dockerClient, err := s.docker.GetClient(pingCtx)
			if err != nil {
				return fmt.Sprintf("connect to Docker: %v", err)
			}
			if _, pingErr := dockerClient.Ping(pingCtx, mobyClient.PingOptions{}); pingErr != nil {
				return pingErr.Error()
			}
			return checkOK
		}(),
	}
	for _, result := range checks {
		if result != checkOK && result != checkDisabled {
			return types.ReadinessResponse{Status: notReadyStatus, Checks: checks}
		}
	}
	return types.ReadinessResponse{Status: readyStatus, Checks: checks}
}
