package engine

import (
	"fmt"
	"os"
	"path/filepath"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/containerd/errdefs"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func configureCodec(spec *specs.Spec, dataDir string, isSubcontainer bool) error {
	value, hasExplicit := spec.Annotations[mountspec.CodecAnnotation]
	if hasExplicit && value != "true" && value != "false" {
		return fmt.Errorf("invalid %s annotation %q", mountspec.CodecAnnotation, value)
	}
	enabled := value == "true"
	if !hasExplicit && spec.Annotations[mountspec.GraphicsAnnotation] == "true" {
		// Leave dev.asl.codec unset so AUTO linkage skips cleanly when the codec split is absent.
		enabled = true
	}
	if !enabled {
		return nil
	}
	if isSubcontainer {
		return fmt.Errorf("%s is not supported on shared-network subcontainers: %w", mountspec.CodecAnnotation, errdefs.ErrNotImplemented)
	}
	if dataDir == "" {
		return fmt.Errorf("%s requested without host data directory", mountspec.CodecAnnotation)
	}
	codecDir := filepath.Join(dataDir, "run", "codec")
	if err := os.MkdirAll(codecDir, 0o700); err != nil {
		return fmt.Errorf("creating codec directory %s: %w", codecDir, err)
	}
	if _, ok := spec.Annotations[mountspec.CodecSocketAnnotation]; !ok {
		spec.Annotations[mountspec.CodecSocketAnnotation] = filepath.Join(codecDir, "video")
	}
	return nil
}
