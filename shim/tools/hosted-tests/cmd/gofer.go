package main

import (
	"errors"
	"fmt"
	"io"
	"os"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/LukeXeon/rosetta/core/pkg/roles/gofer"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

type goferProxy struct{ *process }

func (p *goferProxy) AttachMounts(request []byte) ([]byte, error) {
	reply, fds, err := p.rpc.exchange(request, nil)
	if err != nil {
		return nil, err
	}
	var delivery hostedpb.LocalMountDelivery
	if err := proto.Unmarshal(reply, &delivery); err != nil {
		closeFDs(fds)
		return nil, err
	}
	if len(fds) != len(delivery.LocalFd) {
		closeFDs(fds)
		return nil, fmt.Errorf("Gofer mount FD count changed")
	}
	for index, fd := range fds {
		delivery.LocalFd[index] = int32(fd)
	}
	encoded, err := proto.Marshal(&delivery)
	if err != nil {
		closeFDs(fds)
	}
	return encoded, err // Ownership now follows the original LocalMountDelivery.
}

func runGofer(dataDir string) error {
	rpc := &packetConn{file: os.NewFile(3, "gofer-test-control")}
	defer rpc.file.Close()
	role, err := gofer.Boot(dataDir)
	if err != nil {
		return err
	}
	defer role.Stop()
	go func() {
		role.WaitDone()
		_ = unix.Shutdown(3, unix.SHUT_RDWR)
	}()
	for {
		request, fds, err := rpc.receive()
		closeFDs(fds)
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		if len(fds) != 0 {
			return fmt.Errorf("unexpected Gofer request FD")
		}
		reply, callErr := role.AttachMounts(request)
		var delivery hostedpb.LocalMountDelivery
		if callErr == nil {
			callErr = proto.Unmarshal(reply, &delivery)
		}
		outgoing := make([]int, len(delivery.LocalFd))
		for index, fd := range delivery.LocalFd {
			outgoing[index] = int(fd)
		}
		err = rpc.reply(reply, outgoing, callErr)
		closeFDs(outgoing)
		if err != nil {
			return err
		}
	}
}
