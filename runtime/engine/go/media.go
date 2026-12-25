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
	if !hasExplicit && spec.Annotations[graphicsAnnotation] == "true" {
		// Leave dev.asl.codec unset so AUTO linkage skips cleanly when the codec split is absent.
		enabled = true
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
