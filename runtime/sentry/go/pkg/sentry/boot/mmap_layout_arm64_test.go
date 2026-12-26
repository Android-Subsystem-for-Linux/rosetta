//go:build (linux || android) && arm64

package boot

import (
	"errors"
	"testing"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/limits"
)

func stackLimitSet(cur uint64) *limits.LimitSet {
	ls := limits.NewLimitSet()
	ls.SetUnchecked(limits.Stack, limits.Limit{Cur: cur, Max: limits.Infinity})
	return ls
}

func TestArm64MmapLayoutConstrainedWindowAndPIE(t *testing.T) {
	t.Cleanup(func() {
		arch.ConfigureAddressSpace(1 << 48)
	})

	const (
		minAddr         = hostarch.Addr(0x10000)
		defaultCapacity = hostarch.Addr(312 << 30)
		v8HintCeiling   = hostarch.Addr(256 << 30)
		minWasmHeadroom = hostarch.Addr(53 << 30)
		iterations      = 256
	)

	var ctx arch.Context64
	arch.ConfigureAddressSpace(1 << 39)
	normalLimits := stackLimitSet(8 << 20)

	for range iterations {
		l, err := ctx.NewMmapLayout(minAddr, defaultCapacity, normalLimits)
		if err != nil {
			t.Fatalf("NewMmapLayout(312GiB, 8MiB stack): %v", err)
		}
		if !l.Valid() {
			t.Fatalf("invalid layout: %+v", l)
		}
		if l.DefaultDirection != arch.MmapTopDown {
			t.Fatalf("DefaultDirection = %v, want MmapTopDown", l.DefaultDirection)
		}
		if l.TopDownBase < v8HintCeiling+minWasmHeadroom {
			t.Fatalf("TopDownBase = %#x leaves < 53 GiB above 256 GiB", l.TopDownBase)
		}
		pie := ctx.PIELoadAddress(l)
		if pie >= v8HintCeiling || pie >= l.TopDownBase {
			t.Fatalf("PIELoadAddress = %#x escaped below 256 GiB / TopDownBase (%#x)", pie, l.TopDownBase)
		}
	}
}

func TestArm64MmapLayoutUnlimitedStackAndVAWidths(t *testing.T) {
	t.Cleanup(func() {
		arch.ConfigureAddressSpace(1 << 48)
	})

	const (
		minAddr    = hostarch.Addr(0x10000)
		iterations = 256
	)

	var ctx arch.Context64
	normalLimits := stackLimitSet(8 << 20)
	unlimitedLimits := stackLimitSet(limits.Infinity)

	for _, taskSize := range []uintptr{1 << 39, 1 << 48} {
		arch.ConfigureAddressSpace(taskSize)
		for _, maxAddr := range []hostarch.Addr{312 << 30, 256 << 30, 64 << 30, 64 << 20} {
			for range iterations {
				for _, ls := range []*limits.LimitSet{normalLimits, unlimitedLimits} {
					l, err := ctx.NewMmapLayout(minAddr, maxAddr, ls)
					if err != nil {
						t.Fatalf("NewMmapLayout(taskSize=%#x, max=%#x, stack=%#x): %v", taskSize, maxAddr, ls.Get(limits.Stack).Cur, err)
					}
					if !l.Valid() {
						t.Fatalf("invalid layout(taskSize=%#x, max=%#x): %+v", taskSize, maxAddr, l)
					}
					if pie := ctx.PIELoadAddress(l); pie >= l.TopDownBase {
						t.Fatalf("PIELoadAddress = %#x >= TopDownBase (%#x) for taskSize=%#x max=%#x", pie, l.TopDownBase, taskSize, maxAddr)
					}
				}
			}
		}
	}
}

func TestArm64MmapLayoutFullWindowsAndEdgeCases(t *testing.T) {
	t.Cleanup(func() {
		arch.ConfigureAddressSpace(1 << 48)
	})

	const minAddr = hostarch.Addr(0x10000)
	var ctx arch.Context64
	normalLimits := stackLimitSet(8 << 20)
	unlimitedLimits := stackLimitSet(limits.Infinity)

	// Full VA39/VA48/VA52 windows keep upstream preferred placement under normal stack limits.
	arch.ConfigureAddressSpace(1 << 39)
	const fullVA39 = hostarch.Addr(1 << 39)
	const va39PIEBase = fullVA39 / 3 * 2
	for range 32 {
		l, err := ctx.NewMmapLayout(minAddr, fullVA39, normalLimits)
		if err != nil {
			t.Fatalf("NewMmapLayout(VA39 full): %v", err)
		}
		if pie := ctx.PIELoadAddress(l); pie < va39PIEBase || pie >= fullVA39 {
			t.Fatalf("VA39 full PIELoadAddress = %#x, want [%#x, %#x)", pie, va39PIEBase, fullVA39)
		}
	}

	arch.ConfigureAddressSpace(1 << 48)
	for range 32 {
		l, err := ctx.NewMmapLayout(minAddr, 1<<48, normalLimits)
		if err != nil {
			t.Fatalf("NewMmapLayout(VA48 full): %v", err)
		}
		if l.TopDownBase < 254<<40 {
			t.Fatalf("VA48 full TopDownBase = %#x, want >= 254 TiB", l.TopDownBase)
		}
	}

	arch.ConfigureAddressSpace(1 << 52)
	for range 32 {
		l, err := ctx.NewMmapLayout(minAddr, 1<<52, normalLimits)
		if err != nil {
			t.Fatalf("NewMmapLayout(VA52 full): %v", err)
		}
		if l.TopDownBase < 2048<<40 {
			t.Fatalf("VA52 full TopDownBase = %#x, want >= 2048 TiB", l.TopDownBase)
		}
	}

	// Zero-span window exercises mmapRand(0) in both NewMmapLayout and PIELoadAddress.
	arch.ConfigureAddressSpace(1 << 39)
	zeroLayout, err := ctx.NewMmapLayout(0, 0, normalLimits)
	if err != nil || !zeroLayout.Valid() {
		t.Fatalf("NewMmapLayout(0, 0) = (%+v, %v), want valid layout", zeroLayout, err)
	}
	if pie := ctx.PIELoadAddress(zeroLayout); pie != 0 {
		t.Fatalf("PIELoadAddress(zeroLayout) = %#x, want 0", pie)
	}

	// Impossible min > max-gap and min > max/3 return EINVAL instead of panicking.
	if _, err := ctx.NewMmapLayout(32<<20, 64<<20, unlimitedLimits); !errors.Is(err, unix.EINVAL) {
		t.Fatalf("NewMmapLayout(min > max-gap) err = %v, want EINVAL", err)
	}
	if _, err := ctx.NewMmapLayout(12<<30, 30<<30, normalLimits); !errors.Is(err, unix.EINVAL) {
		t.Fatalf("NewMmapLayout(min > max/3) err = %v, want EINVAL", err)
	}
}
