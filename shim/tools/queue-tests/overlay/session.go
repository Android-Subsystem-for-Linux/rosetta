//go:build arm64

package systrap

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"sync/atomic"
	"time"
)

// ShimQueueProbeRun uses the actual Go producer and context wait primitives.
func ShimQueueProbeRun(path string, rounds int, timeout time.Duration, reuse, event string) error {
	if rounds <= 0 || timeout <= 0 {
		return fmt.Errorf("rounds and timeout must be positive")
	}
	if reuse != "released" && reuse != "state" {
		return fmt.Errorf("reuse must be released or state")
	}
	f, err := shimQueueNew(event)
	if err != nil {
		return err
	}
	defer f.close()
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	command := exec.CommandContext(ctx, path, f.arguments()...)
	command.ExtraFiles = []*os.File{f.file}
	command.Stderr = os.Stderr
	input, err := command.StdinPipe()
	if err != nil {
		return err
	}
	defer input.Close()
	reader, writer, err := os.Pipe()
	if err != nil {
		return err
	}
	defer reader.Close()
	command.Stdout = writer
	if err := command.Start(); err != nil {
		writer.Close()
		return err
	}
	writer.Close()
	exited := make(chan error, 1)
	go func() {
		err := command.Wait()
		// Only confirmed process death cancels pending contexts. The real helper
		// transitions None to UnexpectedDeath and wakes the original futex.
		f.process.dead.Store(true)
		f.process.wakeAllContexts()
		exited <- err
	}()
	waited := false
	defer func() {
		if !waited {
			cancel()
			<-exited
		}
	}()
	output := bufio.NewReader(reader)
	line, err := output.ReadString('\n')
	if err != nil || line != "READY\n" {
		return fmt.Errorf("peer readiness: %q %v", line, err)
	}
	start := atomic.LoadUint32(&f.queue.start)
	for round := 0; round < rounds; round++ {
		if err := f.round(ctx, round, reuse); err != nil {
			return err
		}
	}
	if err := input.Close(); err != nil {
		return err
	}
	if _, err := io.Copy(os.Stdout, output); err != nil {
		return err
	}
	err = <-exited
	waited = true
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if err != nil {
		return fmt.Errorf("Rust peer: %w", err)
	}
	end := atomic.LoadUint32(&f.queue.end)
	if end != start+uint32(rounds) || atomic.LoadUint32(&f.queue.start) != end {
		return fmt.Errorf("queue ticket count differs after %d rounds", rounds)
	}
	restarts := 0
	if event == "syscall" {
		restarts = (rounds + 7) / 8
	}
	fmt.Printf("actual Go queue/context interoperation: PASS event=%s reuse=%s rounds=%d restart_low32=%d begin=%d end=%d wrapped=%t active=%d spinning=%d to_wake=%d\n", event, reuse, rounds, restarts, start, end, end < start, atomic.LoadUint32(&f.queue.numActiveThreads), atomic.LoadUint32(&f.queue.numSpinningThreads), atomic.LoadUint32(&f.queue.numThreadsToWakeup))
	return nil
}
