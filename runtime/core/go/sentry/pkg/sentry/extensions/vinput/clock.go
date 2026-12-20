package vinput

const maxInputTimestampAgeUs = 100_000

// translateEventTime maps a host CLOCK_MONOTONIC event timestamp (evSec, evUsec) into the guest
// clock domain anchored at guestNowUs while preserving sub-frame inter-event deltas. Zero
// timestamps fall back to guestNowUs. Returned microseconds are clamped to lastUs for monotonic
// ordering within the same clock domain.
func translateEventTime(evSec, evUsec, hostMonoUs, guestNowUs, lastUs int64) (int64, int64, int64) {
	us := guestNowUs
	if evSec != 0 || evUsec != 0 {
		evUs := evSec*1_000_000 + evUsec
		age := hostMonoUs - evUs
		if age < 0 {
			age = 0
		} else if age > maxInputTimestampAgeUs {
			age = maxInputTimestampAgeUs
		}
		us = max(int64(0), guestNowUs-age)
	}
	if us < lastUs {
		us = lastUs
	}
	return us / 1_000_000, us % 1_000_000, us
}
