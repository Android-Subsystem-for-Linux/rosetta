package engine

import (
	"fmt"
	"os"
	"path/filepath"

	"github.com/containerd/errdefs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

const (
	codecAnnotation        = "dev.asl.codec"
	codecSocketAnnotation  = "dev.asl.codec.socket"
	cameraAnnotation       = "dev.asl.camera"
	cameraSocketAnnotation = "dev.asl.camera.socket"
)

func configureCodec(spec *specs.Spec, dataDir string, isSubcontainer bool) error {
	value, hasExplicit := spec.Annotations[codecAnnotation]
	if hasExplicit && value != "true" && value != "false" {
		return fmt.Errorf("invalid %s annotation %q", codecAnnotation, value)
	}
	enabled := value == "true"
	if !hasExplicit && spec.Annotations[displayAnnotation] == "true" {
		enabled = true
		spec.Annotations[codecAnnotation] = "true"
	}
	if !enabled {
		return nil
	}
	if isSubcontainer {
		return fmt.Errorf("%s is not supported on shared-network subcontainers: %w", codecAnnotation, errdefs.ErrNotImplemented)
	}
	if dataDir == "" {
		return fmt.Errorf("%s requested without host data directory", codecAnnotation)
	}
	codecDir := filepath.Join(dataDir, "run", "codec")
	if err := os.MkdirAll(codecDir, 0o700); err != nil {
		return fmt.Errorf("creating codec directory %s: %w", codecDir, err)
	}
	if _, ok := spec.Annotations[codecSocketAnnotation]; !ok {
		spec.Annotations[codecSocketAnnotation] = filepath.Join(codecDir, "video")
	}
	return nil
}

func configureCamera(spec *specs.Spec, dataDir string, isSubcontainer bool) error {
	value, ok := spec.Annotations[cameraAnnotation]
	if !ok || value == "false" {
		return nil
	}
	if value != "true" {
		return fmt.Errorf("invalid %s annotation %q", cameraAnnotation, value)
	}
	if isSubcontainer {
		return fmt.Errorf("%s is not supported on shared-network subcontainers: %w", cameraAnnotation, errdefs.ErrNotImplemented)
	}
	if dataDir == "" {
		return fmt.Errorf("%s requested without host data directory", cameraAnnotation)
	}
	cameraDir := filepath.Join(dataDir, "run", "camera")
	if err := os.MkdirAll(cameraDir, 0o700); err != nil {
		return fmt.Errorf("creating camera directory %s: %w", cameraDir, err)
	}
	if _, ok := spec.Annotations[cameraSocketAnnotation]; !ok {
		spec.Annotations[cameraSocketAnnotation] = filepath.Join(cameraDir, "camera")
	}
	return nil
}
