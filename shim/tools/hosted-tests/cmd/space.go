package main

import (
	"encoding/binary"
	"fmt"
)

type addressSpace struct {
	*process
	id    string
	ready []byte
}

func (s *addressSpace) ID() string    { return s.id }
func (s *addressSpace) Ready() []byte { return s.ready }
func (s *addressSpace) Detach() error { return s.detach() }

func (s *addressSpace) CreateThread(id, fd int64) (int64, error) {
	if id < 0 || id > 1<<32-1 || fd < 0 {
		return 0, fmt.Errorf("invalid CreateThread arguments")
	}
	packet := make([]byte, 5)
	packet[0] = 1
	binary.LittleEndian.PutUint32(packet[1:], uint32(id))
	reply, fds, err := s.rpc.exchange(packet, []int{int(fd)})
	closeFDs(fds)
	if err != nil {
		return 0, err
	}
	if len(reply) != 4 || len(fds) != 0 {
		return 0, fmt.Errorf("invalid CreateThread reply")
	}
	return int64(int32(binary.LittleEndian.Uint32(reply))), nil
}

func (s *addressSpace) StartThread(id int64) error {
	if id < 0 || id > 1<<32-1 {
		return fmt.Errorf("invalid StartThread ID")
	}
	packet := make([]byte, 5)
	packet[0] = 2
	binary.LittleEndian.PutUint32(packet[1:], uint32(id))
	reply, fds, err := s.rpc.exchange(packet, nil)
	closeFDs(fds)
	if err == nil && (len(reply) != 0 || len(fds) != 0) {
		return fmt.Errorf("invalid StartThread reply")
	}
	return err
}
