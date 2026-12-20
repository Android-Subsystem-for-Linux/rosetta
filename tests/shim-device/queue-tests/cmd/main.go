package main

import (
	"flag"
	"fmt"
	"os"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/platform/asl"
)

func main() {
	timeout := flag.Duration("timeout", 30*time.Second, "complete diagnostic session deadline")
	rounds := flag.Int("rounds", 64, "actual producer/resume count; 16390 crosses natural uint32 ticket wrap")
	reuse := flag.String("reuse", "released", "released: detached queue across slots; state: detached queue reusing slot 0; affine: affine doorbell handover on slot 0")
	event := flag.String("event", "syscall", "syscall, read, write, or queued interrupt")
	flag.Parse()
	if flag.NArg() != 1 {
		fmt.Fprintln(os.Stderr, "usage: queue-probe [-rounds=64] [-timeout=30s] [-reuse=released|state|affine] [-event=syscall|read|write|interrupt] RUST_PEER")
		os.Exit(2)
	}
	if err := asl.ShimQueueProbeRun(flag.Arg(0), *rounds, *timeout, *reuse, *event); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
