package main

import (
	"flag"
	"fmt"
	"os"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap"
)

func main() {
	timeout := flag.Duration("timeout", 30*time.Second, "complete diagnostic session deadline")
	rounds := flag.Int("rounds", 64, "actual producer/resume count; 16390 crosses natural uint32 ticket wrap")
	reuse := flag.String("reuse", "released", "released: wait for ThreadID return; state: immediately reuse slot 0 after completion state")
	event := flag.String("event", "syscall", "syscall, read, write, or queued interrupt")
	flag.Parse()
	if flag.NArg() != 1 {
		fmt.Fprintln(os.Stderr, "usage: queue-probe [-rounds=64] [-timeout=30s] [-reuse=released|state] [-event=syscall|read|write|interrupt] RUST_PEER")
		os.Exit(2)
	}
	if err := systrap.ShimQueueProbeRun(flag.Arg(0), *rounds, *timeout, *reuse, *event); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
