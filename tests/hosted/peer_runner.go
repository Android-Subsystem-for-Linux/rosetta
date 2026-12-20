//go:build arm64

package asl

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"time"
)

// runRustPeer launches a Rust device test peer with extraFiles attached,
// waits for its "READY\n" handshake, runs body, and drains peer output/exit.
func runRustPeer(
	path string,
	args []string,
	extraFiles []*os.File,
	timeout time.Duration,
	onExit func(),
	body func(ctx context.Context) error,
) error {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	command := exec.CommandContext(ctx, path, args...)
	command.ExtraFiles = extraFiles
	command.Stderr = os.Stderr
	input, err := command.StdinPipe()
	if err != nil {
		return err
	}
	defer func() { _ = input.Close() }()
	reader, writer, err := os.Pipe()
	if err != nil {
		return err
	}
	defer func() { _ = reader.Close() }()
	command.Stdout = writer
	if err := command.Start(); err != nil {
		_ = writer.Close()
		return fmt.Errorf("start Rust peer: %w", err)
	}
	_ = writer.Close()
	exited := make(chan error, 1)
	go func() {
		err := command.Wait()
		if onExit != nil {
			onExit()
		}
		exited <- err
	}()
	waited := false
	defer func() {
		if !waited {
			cancel()
			<-exited //nolint:errcheck // cleanup drain after context cancel
		}
	}()
	output := bufio.NewReader(reader)
	line, err := output.ReadString('\n')
	if err != nil || line != "READY\n" {
		return fmt.Errorf("rust peer readiness: line=%q error=%w", line, err)
	}
	if err := body(ctx); err != nil {
		return err
	}
	if err := input.Close(); err != nil {
		return fmt.Errorf("stop Rust peer: %w", err)
	}
	if _, err := io.Copy(os.Stdout, output); err != nil {
		return fmt.Errorf("read Rust peer completion: %w", err)
	}
	err = <-exited
	waited = true
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if err != nil {
		return fmt.Errorf("rust peer exited: %w", err)
	}
	return nil
}
