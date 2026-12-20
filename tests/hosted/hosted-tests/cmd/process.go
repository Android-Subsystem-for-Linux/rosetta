package main

import (
	"context"
	"fmt"
	"os"
	"os/exec"
)

type process struct {
	command *exec.Cmd
	rpc     *packetConn
	done    chan struct{}
	err     error // Published by closing done, read only after receiving done.
}

func spawn(ctx context.Context, path string, inherited []*os.File) (*process, error) {
	rpc, rpcRemote, err := packetPair()
	if err != nil {
		return nil, err
	}
	defer func() { _ = rpcRemote.Close() }()
	command := exec.CommandContext(ctx, path)
	command.ExtraFiles = append(append([]*os.File(nil), inherited...), rpcRemote)
	command.Stdout, command.Stderr = os.Stderr, os.Stderr
	if err := command.Start(); err != nil {
		_ = rpc.file.Close()
		return nil, err
	}
	p := &process{
		command: command,
		rpc:     rpc,
		done:    make(chan struct{}),
	}
	go func() {
		p.err = command.Wait()
		fmt.Fprintf(os.Stderr, "hosted child pid=%d exited: %v\n", command.Process.Pid, p.err)
		close(p.done)
	}()
	return p, nil
}

func (p *process) abort() {
	if p == nil {
		return
	}
	_ = p.command.Process.Kill()
	<-p.done
	_ = p.rpc.file.Close()
}

func (p *process) detach() error {
	if p == nil {
		return nil
	}
	// Attachment.Revoke already revoked the original kill writer. Process exit,
	// rather than a closed transport or a failed request, confirms Detach.
	<-p.done
	_ = p.rpc.file.Close()
	return nil
}
