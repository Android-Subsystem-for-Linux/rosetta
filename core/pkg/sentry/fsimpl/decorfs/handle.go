//go:build linux || android

// Copyright 2019 The gVisor Authors.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

package decorfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fd"
	"gvisor.dev/gvisor/pkg/safemem"
	"gvisor.dev/gvisor/pkg/sentry/hostfd"
	"gvisor.dev/gvisor/pkg/sync"
)

var noHandle = handle{
	fd: -1,
}

// handle represents one opened host file descriptor used by decorfs.
//
// These are explicitly not savable.
type handle struct {
	fd int32 // -1 if unavailable
}

func (h *handle) close(ctx context.Context) {
	if h.fd >= 0 {
		_ = unix.Close(int(h.fd))
		h.fd = -1
	}
}

func (h *handle) readToBlocksAt(ctx context.Context, dsts safemem.BlockSeq, offset uint64) (uint64, error) {
	if dsts.IsEmpty() {
		return 0, nil
	}
	if h.fd < 0 {
		return 0, unix.EBADF
	}
	ctx.UninterruptibleSleepStart()
	n, err := hostfd.Preadv2(h.fd, dsts, int64(offset), 0 /* flags */)
	ctx.UninterruptibleSleepFinish()
	return n, err
}

func (h *handle) writeFromBlocksAt(ctx context.Context, srcs safemem.BlockSeq, offset uint64) (uint64, error) {
	if srcs.IsEmpty() {
		return 0, nil
	}
	if h.fd < 0 {
		return 0, unix.EBADF
	}
	ctx.UninterruptibleSleepStart()
	n, err := hostfd.Pwritev2(h.fd, srcs, int64(offset), 0 /* flags */)
	ctx.UninterruptibleSleepFinish()
	return n, err
}

// handleReadWriter adapts a host stream; each transfer uses its current position.
type handleReadWriter struct {
	ctx context.Context
	h   handle
}

var handleReadWriterPool = sync.Pool{
	New: func() any {
		return &handleReadWriter{}
	},
}

func getHandleReadWriter(ctx context.Context, h *handle) *handleReadWriter {
	rw := handleReadWriterPool.Get().(*handleReadWriter)
	rw.ctx = ctx
	rw.h = *h
	return rw
}

func putHandleReadWriter(rw *handleReadWriter) {
	rw.ctx = nil
	rw.h = noHandle
	handleReadWriterPool.Put(rw)
}

// Read implements io.Reader.Read.
func (rw *handleReadWriter) Read(dst []byte) (int, error) {
	n, err := fd.NewReadWriter(int(rw.h.fd)).Read(dst)
	return int(n), err
}

// Write implements io.Writer.Write.
func (rw *handleReadWriter) Write(src []byte) (int, error) {
	n, err := fd.NewReadWriter(int(rw.h.fd)).Write(src)
	return int(n), err
}

// ReadToBlocks implements safemem.Reader.ReadToBlocks.
func (rw *handleReadWriter) ReadToBlocks(dsts safemem.BlockSeq) (uint64, error) {
	return rw.h.readToBlocksAt(rw.ctx, dsts, ^uint64(0))
}

// WriteFromBlocks implements safemem.Writer.WriteFromBlocks.
func (rw *handleReadWriter) WriteFromBlocks(srcs safemem.BlockSeq) (uint64, error) {
	return rw.h.writeFromBlocksAt(rw.ctx, srcs, ^uint64(0))
}
