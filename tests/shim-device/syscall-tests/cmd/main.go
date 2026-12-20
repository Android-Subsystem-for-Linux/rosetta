package main

import (
	"flag"
	"fmt"
	"os"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/platform/asl"
)

func main() {
	timeout := flag.Duration("timeout", 30*time.Second, "deadline for the complete peer session")
	flag.Parse()
	if flag.NArg() != 1 {
		fmt.Fprintln(os.Stderr, "usage: syscall-probe [-timeout=30s] RUST_PEER")
		os.Exit(2)
	}
	if err := asl.ShimProbeRun(flag.Arg(0), *timeout); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	fmt.Println("actual Go asl mappingChannel interoperation: PASS")
}
