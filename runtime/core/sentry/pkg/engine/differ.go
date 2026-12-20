package engine

import (
	"archive/tar"
	"context"
	"crypto/rand"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
	"slices"
	"strings"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/engine/internal/layer"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/fsimpl/decorfs"
	"github.com/containerd/containerd/v2/core/content"
	"github.com/containerd/containerd/v2/core/diff"
	"github.com/containerd/containerd/v2/core/metadata"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/containerd/containerd/v2/pkg/archive/compression"
	"github.com/containerd/containerd/v2/pkg/epoch"
	"github.com/containerd/containerd/v2/pkg/labels"
	"github.com/containerd/containerd/v2/plugins"
	"github.com/containerd/errdefs"
	"github.com/containerd/log"
	"github.com/containerd/plugin"
	"github.com/containerd/plugin/registry"
	"github.com/moby/moby/v2/daemon/snapshotter"
	"github.com/opencontainers/go-digest"
	ocispec "github.com/opencontainers/image-spec/specs-go/v1"
)

// differID is the ID of the differ, which the containerd configuration that
// Start writes selects in the diff service.
const differID = "asl"

// layerDiffer is containerd's differ for layer directories. containerd's
// walking differ mounts snapshots on the host to apply and compare layers; this
// one reads and writes the layer directory of a snapshot through decorfs.
type layerDiffer struct {
	store content.Store
	host  *decorfs.Host
}

func registerDiffer(host *decorfs.Host) {
	registry.Register(&plugin.Registration{
		Type:     plugins.DiffPlugin,
		ID:       differID,
		Requires: []plugin.Type{plugins.MetadataPlugin},
		InitFn: func(ic *plugin.InitContext) (any, error) {
			md, err := ic.GetSingle(plugins.MetadataPlugin)
			if err != nil {
				return nil, err
			}
			return &layerDiffer{store: md.(*metadata.DB).ContentStore(), host: host}, nil
		},
	})
}

func (d *layerDiffer) Apply(ctx context.Context, desc ocispec.Descriptor, mounts []mount.Mount, opts ...diff.ApplyOpt) (ocispec.Descriptor, error) {
	var config diff.ApplyConfig
	for _, opt := range opts {
		if err := opt(ctx, desc, &config); err != nil {
			return ocispec.Descriptor{}, fmt.Errorf("applying layer option: %w", err)
		}
	}
	// The layer goes into the writable directory of the snapshot, as
	// containerd's overlay applier writes into the upper directory.
	dir, err := snapshotter.WritableDir(mounts)
	if err != nil {
		return ocispec.Descriptor{}, err
	}
	ra, err := d.store.ReaderAt(ctx, desc)
	if err != nil {
		return ocispec.Descriptor{}, fmt.Errorf("reading layer %s: %w", desc.Digest, err)
	}
	// Closing a read-only blob or the processors after a read has nothing to report.
	defer func() { _ = ra.Close() }()
	r := content.NewReader(ra)
	if config.Progress != nil {
		r = &progressReader{r: r, progress: config.Progress}
	}

	// Decompress and decrypt the blob to the uncompressed tar, as containerd's
	// file system applier does.
	processors := []diff.StreamProcessor{diff.NewProcessorChain(desc.MediaType, r)}
	defer func() {
		for i := len(processors) - 1; i >= 0; i-- {
			_ = processors[i].Close()
		}
	}()
	for processors[len(processors)-1].MediaType() != ocispec.MediaTypeImageLayer {
		processor, err := diff.GetProcessor(ctx, processors[len(processors)-1], config.ProcessorPayloads)
		if err != nil {
			return ocispec.Descriptor{}, fmt.Errorf("stream processor for %s: %w", desc.MediaType, err)
		}
		processors = append(processors, processor)
	}
	tarStream := processors[len(processors)-1]

	digester := digest.Canonical.Digester()
	counter := &countingReader{r: io.TeeReader(tarStream, digester.Hash())}
	if err := layer.Apply(d.host, dir, counter); err != nil {
		return ocispec.Descriptor{}, fmt.Errorf("applying layer %s to %s: %w", desc.Digest, dir, err)
	}
	// The digest covers the whole stream, including padding after the tar end.
	if _, err := io.Copy(io.Discard, counter); err != nil {
		return ocispec.Descriptor{}, err
	}
	for _, p := range processors {
		if failed, ok := p.(interface{ Err() error }); ok && failed.Err() != nil {
			return ocispec.Descriptor{}, failed.Err()
		}
	}
	return ocispec.Descriptor{MediaType: ocispec.MediaTypeImageLayer, Size: counter.n, Digest: digester.Digest()}, nil
}

func (d *layerDiffer) Compare(ctx context.Context, lower, upper []mount.Mount, opts ...diff.Opt) (ocispec.Descriptor, error) {
	var config diff.Config
	for _, opt := range opts {
		if err := opt(&config); err != nil {
			return ocispec.Descriptor{}, err
		}
	}
	if tm := epoch.FromContext(ctx); tm != nil && config.SourceDateEpoch == nil {
		config.SourceDateEpoch = tm
	}
	dir, empty, err := diffUpperDir(lower, upper)
	if err != nil {
		return ocispec.Descriptor{}, err
	}
	compressionType, err := resolveCompression(&config)
	if err != nil {
		return ocispec.Descriptor{}, err
	}
	return d.writeLayerBlob(ctx, dir, empty, &config, compressionType)
}

func (d *layerDiffer) writeLayerBlob(ctx context.Context, dir string, empty bool, config *diff.Config, compressionType compression.Compression) (ocispec.Descriptor, error) {
	newRef := config.Reference == ""
	if newRef {
		config.Reference = uniqueDiffRef()
	}
	cw, err := d.store.Writer(ctx, content.WithRef(config.Reference), content.WithDescriptor(ocispec.Descriptor{MediaType: config.MediaType}))
	if err != nil {
		return ocispec.Descriptor{}, fmt.Errorf("opening diff writer: %w", err)
	}
	var errOpen error
	defer func() {
		if errOpen != nil {
			_ = cw.Close()
			if newRef {
				if abortErr := d.store.Abort(ctx, config.Reference); abortErr != nil {
					log.G(ctx).WithError(abortErr).WithField("ref", config.Reference).Warn("aborting diff upload")
				}
			}
		}
	}()
	if !newRef {
		if errOpen = cw.Truncate(0); errOpen != nil {
			return ocispec.Descriptor{}, errOpen
		}
	}

	writeTar := func(w io.Writer) error {
		if empty {
			return tar.NewWriter(w).Close()
		}
		return layer.Export(d.host, dir, w, config.SourceDateEpoch)
	}
	uncompressed, errOpen := streamTar(cw, writeTar, config, compressionType)
	if errOpen != nil {
		return ocispec.Descriptor{}, errOpen
	}
	if config.Labels == nil {
		config.Labels = make(map[string]string)
	}
	if uncompressed != "" {
		config.Labels[labels.LabelUncompressed] = uncompressed.String()
	}
	dgst := cw.Digest()
	if errOpen = cw.Commit(ctx, 0, dgst, content.WithLabels(config.Labels)); errOpen != nil {
		if !errdefs.IsAlreadyExists(errOpen) {
			return ocispec.Descriptor{}, fmt.Errorf("committing diff blob: %w", errOpen)
		}
		errOpen = nil
	}
	info, err := d.store.Info(ctx, dgst)
	if err != nil {
		return ocispec.Descriptor{}, fmt.Errorf("reading committed diff info: %w", err)
	}
	if uncompressed != "" && info.Labels[labels.LabelUncompressed] == "" {
		if info.Labels == nil {
			info.Labels = make(map[string]string)
		}
		info.Labels[labels.LabelUncompressed] = uncompressed.String()
		if _, err := d.store.Update(ctx, info, "labels."+labels.LabelUncompressed); err != nil {
			return ocispec.Descriptor{}, fmt.Errorf("updating uncompressed label: %w", err)
		}
	}
	return ocispec.Descriptor{MediaType: config.MediaType, Size: info.Size, Digest: info.Digest}, nil
}

func streamTar(cw content.Writer, writeTar func(io.Writer) error, config *diff.Config, compressionType compression.Compression) (digest.Digest, error) {
	if compressionType == compression.Uncompressed {
		if err := writeTar(cw); err != nil {
			return "", fmt.Errorf("writing layer diff: %w", err)
		}
		return cw.Digest(), nil
	}
	dgstr := digest.SHA256.Digester()
	var (
		compressed io.WriteCloser
		err        error
	)
	if config.Compressor != nil {
		compressed, err = config.Compressor(cw, config.MediaType)
	} else {
		compressed, err = compression.CompressStream(cw, compressionType)
	}
	if err != nil {
		return "", fmt.Errorf("creating diff compressor: %w", err)
	}
	writeErr := writeTar(io.MultiWriter(compressed, dgstr.Hash()))
	closeErr := compressed.Close()
	if err := errors.Join(writeErr, closeErr); err != nil {
		return "", fmt.Errorf("writing compressed layer diff: %w", err)
	}
	return dgstr.Digest(), nil
}

func resolveCompression(config *diff.Config) (compression.Compression, error) {
	if config.Compressor != nil {
		if config.MediaType == "" {
			return compression.Unknown, errors.New("media type must be specified when using custom compressor")
		}
		return compression.Unknown, nil
	}
	if config.MediaType == "" {
		config.MediaType = ocispec.MediaTypeImageLayerGzip
	}
	switch config.MediaType {
	case ocispec.MediaTypeImageLayer:
		return compression.Uncompressed, nil
	case ocispec.MediaTypeImageLayerGzip:
		return compression.Gzip, nil
	case ocispec.MediaTypeImageLayerZstd:
		return compression.Zstd, nil
	default:
		return compression.Unknown, fmt.Errorf("unsupported diff media type %q: %w", config.MediaType, errdefs.ErrNotImplemented)
	}
}

// diffUpperDir returns the single layer directory added on top of lower by
// upper, or empty=true when both stacks denote the same layers.
func diffUpperDir(lower, upper []mount.Mount) (dir string, empty bool, err error) {
	lowerLayers, err := mountLayers(lower)
	if err != nil {
		return "", false, err
	}
	upperLayers, err := mountLayers(upper)
	if err != nil {
		return "", false, err
	}
	if slices.Equal(upperLayers, lowerLayers) {
		return "", true, nil
	}
	if len(upperLayers) == len(lowerLayers)+1 && slices.Equal(upperLayers[1:], lowerLayers) {
		return upperLayers[0], false, nil
	}
	return "", false, fmt.Errorf("comparing non-adjacent layer stacks (%d lower, %d upper): %w", len(lowerLayers), len(upperLayers), errdefs.ErrNotImplemented)
}

func mountLayers(mounts []mount.Mount) ([]string, error) {
	if len(mounts) == 0 {
		return nil, nil
	}
	if len(mounts) != 1 {
		return nil, fmt.Errorf("comparing %d mounts: %w", len(mounts), errdefs.ErrNotImplemented)
	}
	m := mounts[0]
	switch m.Type {
	case "bind":
		return []string{m.Source}, nil
	case "overlay":
		var upper string
		var lowers []string
		for _, opt := range m.Options {
			key, val, _ := strings.Cut(opt, "=")
			switch key {
			case "upperdir":
				upper = val
			case "lowerdir":
				lowers = strings.Split(val, ":")
			}
		}
		layers := make([]string, 0, 1+len(lowers))
		if upper != "" {
			layers = append(layers, upper)
		}
		layers = append(layers, lowers...)
		if len(layers) == 0 {
			return nil, fmt.Errorf("overlay mount without layers: %q", m.Options)
		}
		return layers, nil
	default:
		return nil, fmt.Errorf("comparing %q mount: %w", m.Type, errdefs.ErrNotImplemented)
	}
}

func uniqueDiffRef() string {
	var b [6]byte
	_, _ = rand.Read(b[:])
	return fmt.Sprintf("asl-diff-%d-%s", time.Now().UnixNano(), base64.URLEncoding.EncodeToString(b[:]))
}

type countingReader struct {
	r io.Reader
	n int64
}

func (c *countingReader) Read(p []byte) (int, error) {
	n, err := c.r.Read(p)
	c.n += int64(n)
	return n, err
}

type progressReader struct {
	r        io.Reader
	progress func(int64)
	n        int64
}

func (p *progressReader) Read(b []byte) (int, error) {
	n, err := p.r.Read(b)
	p.n += int64(n)
	p.progress(p.n)
	return n, err
}
