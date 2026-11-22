package engine

import (
	"context"
	"fmt"
	"io"

	"github.com/LukeXeon/rosetta/core/pkg/engine/internal/layer"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/decorfs"
	"github.com/containerd/containerd/v2/core/content"
	"github.com/containerd/containerd/v2/core/diff"
	"github.com/containerd/containerd/v2/core/metadata"
	"github.com/containerd/containerd/v2/core/mount"
	"github.com/containerd/containerd/v2/plugins"
	"github.com/containerd/errdefs"
	"github.com/containerd/plugin"
	"github.com/containerd/plugin/registry"
	"github.com/moby/moby/v2/daemon/snapshotter"
	"github.com/opencontainers/go-digest"
	ocispec "github.com/opencontainers/image-spec/specs-go/v1"
)

// differID is the ID of the differ, which the containerd configuration that
// Start writes selects in the diff service.
const differID = "rosetta"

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
	r := io.Reader(content.NewReader(ra))
	if config.Progress != nil {
		r = &progressReader{r: r, progress: config.Progress}
	}

	// Decompress and decrypt the blob to the uncompressed tar, as containerd's
	// file system applier does.
	processors := []diff.StreamProcessor{diff.NewProcessorChain(desc.MediaType, r)}
	for processors[len(processors)-1].MediaType() != ocispec.MediaTypeImageLayer {
		processor, err := diff.GetProcessor(ctx, processors[len(processors)-1], config.ProcessorPayloads)
		if err != nil {
			return ocispec.Descriptor{}, fmt.Errorf("stream processor for %s: %w", desc.MediaType, err)
		}
		processors = append(processors, processor)
	}
	tarStream := processors[len(processors)-1]
	defer func() { _ = tarStream.Close() }()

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

func (d *layerDiffer) Compare(context.Context, []mount.Mount, []mount.Mount, ...diff.Opt) (ocispec.Descriptor, error) {
	return ocispec.Descriptor{}, fmt.Errorf("comparing layers: %w", errdefs.ErrNotImplemented)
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
