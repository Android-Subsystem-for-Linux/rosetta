//go:build linux || android

package hostdev

import (
	"sync"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

// AhbChannel identifies one persistent bidirectional (ctrl, side) socketpair
// link between an AHB producer service and an AHB consumer service.
type AhbChannel struct {
	ProducerPeerID    uint64
	ConsumerChannelID uint64
}

type ahbPairKey struct {
	producer string
	consumer string
}

type ahbChannelEntry struct {
	done  chan struct{}
	ready bool
	ch    AhbChannel
}

// AhbBroker manages persistent cross-process (ctrl, side) socketpair channels
// between AHB producers and consumers for one Sentry container lifetime.
type AhbBroker struct {
	mu       sync.Mutex
	channels map[ahbPairKey]*ahbChannelEntry
}

// NewAhbBroker creates a container-scoped AHB channel broker.
func NewAhbBroker() *AhbBroker {
	return &AhbBroker{
		channels: make(map[ahbPairKey]*ahbChannelEntry),
	}
}

// EnsureChannel returns the cached (ProducerPeerID, ConsumerChannelID) pair for
// (producerKey, consumerKey), establishing a fresh (ctrl, side) socketpair once
// per pair and single-flighting concurrent callers.
func (b *AhbBroker) EnsureChannel(
	producerKey, consumerKey string,
	attachProducer func(ctrlFD, sideFD int) (uint64, error),
	attachConsumer func(ctrlFD, sideFD int) (uint64, error),
) (AhbChannel, error) {
	if b == nil || producerKey == "" || consumerKey == "" || attachProducer == nil || attachConsumer == nil {
		return AhbChannel{}, linuxerr.EINVAL
	}
	key := ahbPairKey{producer: producerKey, consumer: consumerKey}
	for {
		b.mu.Lock()
		if entry, ok := b.channels[key]; ok {
			if entry.ready {
				ch := entry.ch
				b.mu.Unlock()
				return ch, nil
			}
			wait := entry.done
			b.mu.Unlock()
			<-wait
			continue
		}
		entry := &ahbChannelEntry{done: make(chan struct{})}
		b.channels[key] = entry
		b.mu.Unlock()

		ch, err := establishAhbChannel(attachProducer, attachConsumer)
		b.mu.Lock()
		if err != nil {
			if b.channels[key] == entry {
				delete(b.channels, key)
			}
			close(entry.done)
			b.mu.Unlock()
			return AhbChannel{}, err
		}
		entry.ch = ch
		entry.ready = true
		close(entry.done)
		b.mu.Unlock()
		return ch, nil
	}
}

// InvalidatePair drops the cached channel between producerKey and consumerKey
// so the next EnsureChannel establishes fresh socketpairs (e.g. after a
// singleton Employee restarts).
func (b *AhbBroker) InvalidatePair(producerKey, consumerKey string) {
	if b == nil {
		return
	}
	b.mu.Lock()
	delete(b.channels, ahbPairKey{producer: producerKey, consumer: consumerKey})
	b.mu.Unlock()
}

// InvalidateKey drops every cached channel referencing key as either producer
// or consumer.
func (b *AhbBroker) InvalidateKey(key string) {
	if b == nil || key == "" {
		return
	}
	b.mu.Lock()
	for pair := range b.channels {
		if pair.producer == key || pair.consumer == key {
			delete(b.channels, pair)
		}
	}
	b.mu.Unlock()
}

func establishAhbChannel(
	attachProducer func(ctrlFD, sideFD int) (uint64, error),
	attachConsumer func(ctrlFD, sideFD int) (uint64, error),
) (AhbChannel, error) {
	ctrlFDs, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_SEQPACKET|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return AhbChannel{}, err
	}
	defer func() {
		_ = unix.Close(ctrlFDs[0])
		_ = unix.Close(ctrlFDs[1])
	}()
	sideFDs, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
	if err != nil {
		return AhbChannel{}, err
	}
	defer func() {
		_ = unix.Close(sideFDs[0])
		_ = unix.Close(sideFDs[1])
	}()

	prodPeerID, err := attachProducer(ctrlFDs[0], sideFDs[0])
	if err != nil {
		return AhbChannel{}, err
	}
	consChanID, err := attachConsumer(ctrlFDs[1], sideFDs[1])
	if err != nil {
		return AhbChannel{}, err
	}
	return AhbChannel{
		ProducerPeerID:    prodPeerID,
		ConsumerChannelID: consChanID,
	}, nil
}
