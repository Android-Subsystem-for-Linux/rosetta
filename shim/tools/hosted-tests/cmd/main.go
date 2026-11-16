package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"runtime/pprof"
	"time"

	"golang.org/x/sys/unix"
)

type values []string

func (v *values) String() string         { return fmt.Sprint([]string(*v)) }
func (v *values) Set(value string) error { *v = append(*v, value); return nil }

type options struct {
	peer, rootfs, dataDir, cwd, stdin, stdout, stderr, logPath string
	timeout                                                    time.Duration
	argv                                                       []string
	environment                                                values
	checkpoint, restore                                        string
	checkpointAfter                                            time.Duration
	leaveRunning                                               bool
}

var stopProfile = func() {}

func main() {
	var o options
	output := flag.String("result", "", "JSON diagnostic report")
	flag.StringVar(&o.peer, "peer", "", "standalone Rust Executor executable")
	flag.StringVar(&o.rootfs, "rootfs", "", "existing ordinary guest rootfs")
	flag.StringVar(&o.dataDir, "data-dir", "", "test app data directory")
	flag.StringVar(&o.logPath, "log", "", "append diagnostics here, including child stderr")
	flag.StringVar(&o.cwd, "cwd", "/", "guest working directory")
	flag.StringVar(&o.stdin, "stdin", "/dev/null", "guest stdin file or -")
	flag.StringVar(&o.stdout, "stdout", "-", "guest stdout file or -")
	flag.StringVar(&o.stderr, "stderr", "-", "guest stderr file or -")
	flag.DurationVar(&o.timeout, "timeout", 60*time.Second, "child cancellation and guest-wait deadline; not a baseline timeout")
	profile := flag.String("cpuprofile", "", "write a Go CPU profile of Sentry and decorfs to this host path")
	flag.Var(&o.environment, "env", "additional guest NAME=VALUE; repeatable")
	flag.StringVar(&o.checkpoint, "checkpoint", "", "checkpoint the container into this device directory after -checkpoint-after")
	flag.DurationVar(&o.checkpointAfter, "checkpoint-after", time.Second, "delay between Start and checkpoint")
	flag.BoolVar(&o.leaveRunning, "leave-running", false, "keep the container running after checkpoint")
	flag.StringVar(&o.restore, "restore", "", "restore the container from this checkpoint directory instead of starting argv")
	flag.Parse()
	if o.logPath != "" {
		file, err := os.OpenFile(o.logPath, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
		if err != nil {
			panic(err)
		}
		// Go mobile package init may have redirected the original descriptors to
		// logcat; restore diagnostics before Sentry/decorfs or Rust child startup.
		for _, fd := range []int{1, 2} {
			if err := unix.Dup3(int(file.Fd()), fd, 0); err != nil {
				panic(err)
			}
		}
		_ = file.Close()
	}
	if o.peer == "" || o.rootfs == "" || o.dataDir == "" || flag.NArg() == 0 || o.timeout <= 0 || (o.checkpoint != "" && o.restore != "") {
		fmt.Fprintln(os.Stderr, "usage: hosted-probe -peer FILE -rootfs DIR -data-dir DIR [options] -- /guest/program [args]")
		os.Exit(2)
	}
	o.argv = flag.Args()
	if *profile != "" {
		file, err := os.Create(*profile)
		if err != nil {
			panic(err)
		}
		if err := pprof.StartCPUProfile(file); err != nil {
			panic(err)
		}
		stopProfile = func() { pprof.StopCPUProfile(); _ = file.Close() }
	}
	for _, path := range []*string{&o.peer, &o.rootfs, &o.dataDir} {
		absolute, err := filepath.Abs(*path)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(2)
		}
		*path = absolute
	}
	report, err := run(o)
	if *output != "" {
		body, encodeErr := json.MarshalIndent(report, "", "  ")
		if encodeErr == nil {
			encodeErr = os.WriteFile(*output, append(body, '\n'), 0o600)
		}
		if encodeErr != nil {
			fmt.Fprintln(os.Stderr, encodeErr)
			os.Exit(1)
		}
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	if report.GuestExit == nil {
		fmt.Fprintln(os.Stderr, "missing actual guest status")
		os.Exit(1)
	}
	stopProfile()
	os.Exit(int(*report.GuestExit))
}
