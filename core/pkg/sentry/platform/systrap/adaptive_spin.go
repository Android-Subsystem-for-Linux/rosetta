// Copyright 2026 The gVisor Authors.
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

package systrap

import "gvisor.dev/gvisor/pkg/atomicbitops"

// adaptiveSpin replaces the fixed deepSleepTimeout of the Sentry fast-path
// dispatcher with a limit that follows the measured workload.
//
// Two quantities are measured on every completed context switch:
//
//   - the wait: how long the Sentry waited for the stub to hand the context
//     back (StateChangedTime - startWaitingTS), i.e. how long the dispatcher
//     would have had to spin to catch it;
//   - the wake penalty: when the Sentry had fallen asleep, how long it took to
//     notice the state change after the stub published it.
//
// Spinning for a wait w costs w of CPU on the dispatcher's core; sleeping
// instead costs the wake penalty in latency. The dispatcher therefore spins
// for twice the recent average wait as long as that is at most 16 times the
// wake penalty, and falls back to the upstream timeout when waits are long
// enough that sleeping is cheap relative to them. All updates are lossy relaxed
// averages: concurrent task goroutines may overwrite each other's samples,
// which only delays adaptation.
type adaptiveSpin struct {
	// wait and wake are exponential moving averages in cputicks().
	wait atomicbitops.Uint64
	wake atomicbitops.Uint64
	// limit is the current spin timeout in cputicks(); the dispatcher sleeps
	// after two consecutive limits without progress, as upstream does with
	// deepSleepTimeout.
	limit atomicbitops.Uint64
}

var spin adaptiveSpin

// reset starts from the upstream behavior: no history, upstream timeout.
func (a *adaptiveSpin) reset() {
	a.wait.Store(0)
	a.wake.Store(deepSleepTimeout)
	a.limit.Store(deepSleepTimeout)
}

//go:nosplit
func (a *adaptiveSpin) timeout() uint64 {
	return a.limit.Load()
}

// record folds one completed switch into the averages. waited is 0 when the
// stub never acknowledged the context; woke is the wake penalty when the
// Sentry was asleep and 0 when it was polling.
//
//go:nosplit
func (a *adaptiveSpin) record(waited, woke cpuTicks) {
	wake := a.wake.Load()
	if woke != 0 {
		wake = average(wake, uint64(woke))
		a.wake.Store(wake)
	}
	if waited == 0 {
		return
	}
	// A wait is worth spinning through while the wake penalty it avoids is at
	// least 1/16 of it.
	ceiling := max(deepSleepTimeout, 16*wake)
	wait := average(a.wait.Load(), min(uint64(waited), 2*ceiling))
	a.wait.Store(wait)
	limit := deepSleepTimeout
	if 2*wait <= ceiling {
		limit = max(deepSleepTimeout, wait)
	}
	if a.limit.Load() != limit {
		a.limit.Store(limit)
	}
}

// average gives each new sample a weight of 1/8.
//
//go:nosplit
func average(current, sample uint64) uint64 {
	if sample >= current {
		return current + (sample-current)>>3
	}
	return current - (current-sample)>>3
}
