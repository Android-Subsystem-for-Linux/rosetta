package vinput

import "testing"

func TestTranslateEventTimeCrossClockDomain(t *testing.T) {
	const hostUptimeUs = int64(22) * 86400 * 1_000_000
	const guestUptimeUs = int64(45) * 1_000_000

	// Historical 120 Hz batch: 8.333ms ago, 4.167ms ago, 0.5ms ago.
	samples := []int64{
		hostUptimeUs - 8_333,
		hostUptimeUs - 4_167,
		hostUptimeUs - 500,
	}
	var lastUs int64
	got := make([]int64, 0, len(samples))
	for _, evUs := range samples {
		sec, usec, nextLast := translateEventTime(evUs/1_000_000, evUs%1_000_000, hostUptimeUs, guestUptimeUs, lastUs)
		lastUs = nextLast
		got = append(got, sec*1_000_000+usec)
	}
	want := []int64{
		guestUptimeUs - 8_333,
		guestUptimeUs - 4_167,
		guestUptimeUs - 500,
	}
	for i := range want {
		if got[i] != want[i] {
			t.Fatalf("sample %d: got %d us, want %d us", i, got[i], want[i])
		}
	}
}

func TestTranslateEventTimeZeroClampingAndMonotonic(t *testing.T) {
	const hostMonoUs = int64(5_000_000_000)
	const guestNowUs = int64(10_000_000)

	// Zero timestamp uses guestNowUs directly.
	sec, usec, lastUs := translateEventTime(0, 0, hostMonoUs, guestNowUs, 0)
	if got := sec*1_000_000 + usec; got != guestNowUs {
		t.Fatalf("zero timestamp: got %d, want %d", got, guestNowUs)
	}

	// Out-of-order older host event cannot regress below lastUs.
	olderHostUs := hostMonoUs - 50_000
	sec, usec, lastUs = translateEventTime(olderHostUs/1_000_000, olderHostUs%1_000_000, hostMonoUs, guestNowUs, lastUs)
	if got := sec*1_000_000 + usec; got != guestNowUs {
		t.Fatalf("monotonic clamp: got %d, want %d", got, guestNowUs)
	}

	// Stale host timestamp older than maxInputTimestampAgeUs clamps age to 100ms.
	staleHostUs := hostMonoUs - 5_000_000
	sec, usec, _ = translateEventTime(staleHostUs/1_000_000, staleHostUs%1_000_000, hostMonoUs, guestNowUs, 0)
	if got, want := sec*1_000_000+usec, guestNowUs-maxInputTimestampAgeUs; got != want {
		t.Fatalf("age cap: got %d, want %d", got, want)
	}

	// Future host timestamp clamps age to 0.
	futureHostUs := hostMonoUs + 25_000
	sec, usec, _ = translateEventTime(futureHostUs/1_000_000, futureHostUs%1_000_000, hostMonoUs, guestNowUs, 0)
	if got := sec*1_000_000 + usec; got != guestNowUs {
		t.Fatalf("future timestamp: got %d, want %d", got, guestNowUs)
	}
}
