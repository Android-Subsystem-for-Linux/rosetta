//go:build linux || android

package bluetooth

import (
	"encoding/binary"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/marshal"
	"gvisor.dev/gvisor/pkg/marshal/primitive"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/syserr"
)

const (
	btOptSec    = 4
	btOptDefer  = 7
	btOptFlush  = 8
	btOptPower  = 9
	btOptSndMTU = 12
	btOptRcvMTU = 13
	btOptPHY    = 14
	btOptMode   = 15

	l2capOptOpts = 1
	l2capOptConn = 2
	l2capOptLM   = 3

	rfcommOptConnInfo = 1
	rfcommOptLM       = 3
)

func (s *btSocket) GetSockName(*kernel.Task) (linux.SockAddr, uint32, *syserr.Error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.protocol == linux.BTPROTO_L2CAP {
		sa := s.localL2
		return &sa, linux.SockAddrL2Size, nil
	}
	sa := s.localRC
	return &sa, linux.SockAddrRCSize, nil
}

func (s *btSocket) GetPeerName(*kernel.Task) (linux.SockAddr, uint32, *syserr.Error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.connected {
		return nil, 0, syserr.ErrNotConnected
	}
	if s.protocol == linux.BTPROTO_L2CAP {
		sa := s.peerL2
		return &sa, linux.SockAddrL2Size, nil
	}
	sa := s.peerRC
	return &sa, linux.SockAddrRCSize, nil
}

func (s *btSocket) GetSockOpt(_ *kernel.Task, level, name int, _ hostarch.Addr, _ int) (marshal.Marshallable, *syserr.Error) {
	if level == linux.SOL_SOCKET {
		return s.getCommonSockOpt(name)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	switch level {
	case linux.SOL_BLUETOOTH:
		return s.getBTOptLocked(name)
	case linux.SOL_L2CAP:
		if s.protocol == linux.BTPROTO_L2CAP {
			return s.getL2CAPOptLocked(name)
		}
	case linux.SOL_RFCOMM:
		if s.protocol == linux.BTPROTO_RFCOMM {
			return s.getRFCOMMOptLocked(name)
		}
	}
	return nil, syserr.ErrProtocolNotAvailable
}

func (s *btSocket) getBTOptLocked(name int) (marshal.Marshallable, *syserr.Error) {
	switch name {
	case btOptSec:
		out := primitive.ByteSlice{s.secLevel, s.secKeySize}
		return &out, nil
	case btOptDefer:
		var v primitive.Int32
		if s.deferSetup {
			v = 1
		}
		return &v, nil
	}
	if s.protocol != linux.BTPROTO_L2CAP {
		return nil, syserr.ErrProtocolNotAvailable
	}
	switch name {
	case btOptSndMTU:
		v := primitive.Uint16(s.omtu)
		return &v, nil
	case btOptRcvMTU:
		v := primitive.Uint16(s.imtu)
		return &v, nil
	case btOptPHY:
		v := primitive.Uint32(0x00000018) // LE 1M TX | RX
		return &v, nil
	case btOptMode:
		v := primitive.Uint8(0x03) // BT_MODE_LE_FLOWCTL
		return &v, nil
	default:
		return nil, syserr.ErrProtocolNotAvailable
	}
}

func (s *btSocket) getL2CAPOptLocked(name int) (marshal.Marshallable, *syserr.Error) {
	switch name {
	case l2capOptOpts:
		out := make(primitive.ByteSlice, 12)
		binary.LittleEndian.PutUint16(out[0:2], s.omtu)
		binary.LittleEndian.PutUint16(out[2:4], s.imtu)
		binary.LittleEndian.PutUint16(out[4:6], 0xFFFF)
		return &out, nil
	case l2capOptConn:
		out := make(primitive.ByteSlice, 6)
		binary.LittleEndian.PutUint16(out[0:2], 1)
		return &out, nil
	case l2capOptLM:
		var v primitive.Int32
		return &v, nil
	default:
		return nil, syserr.ErrProtocolNotAvailable
	}
}

func (*btSocket) getRFCOMMOptLocked(name int) (marshal.Marshallable, *syserr.Error) {
	switch name {
	case rfcommOptConnInfo:
		out := make(primitive.ByteSlice, 6)
		binary.LittleEndian.PutUint16(out[0:2], 1)
		return &out, nil
	case rfcommOptLM:
		var v primitive.Int32
		return &v, nil
	default:
		return nil, syserr.ErrProtocolNotAvailable
	}
}

func (s *btSocket) SetSockOpt(_ *kernel.Task, level, name int, opt []byte) *syserr.Error {
	if level == linux.SOL_SOCKET {
		return s.setCommonSockOpt(name, opt)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	switch level {
	case linux.SOL_BLUETOOTH:
		return s.setBTOptLocked(name, opt)
	case linux.SOL_L2CAP:
		if s.protocol == linux.BTPROTO_L2CAP {
			switch name {
			case l2capOptOpts:
				if len(opt) >= 4 {
					s.omtu = binary.LittleEndian.Uint16(opt[0:2])
					s.imtu = binary.LittleEndian.Uint16(opt[2:4])
				}
				return nil
			case l2capOptLM:
				return nil
			}
		}
	case linux.SOL_RFCOMM:
		if s.protocol == linux.BTPROTO_RFCOMM && name == rfcommOptLM {
			return nil
		}
	}
	return syserr.ErrProtocolNotAvailable
}

func (s *btSocket) setBTOptLocked(name int, opt []byte) *syserr.Error {
	switch name {
	case btOptSec:
		if len(opt) >= 1 {
			s.secLevel = opt[0]
		}
		if len(opt) >= 2 {
			s.secKeySize = opt[1]
		}
		return nil
	case btOptDefer:
		if len(opt) < sizeOfInt32 {
			return syserr.ErrInvalidArgument
		}
		s.deferSetup = binary.LittleEndian.Uint32(opt) != 0
		return nil
	}
	if s.protocol != linux.BTPROTO_L2CAP {
		return syserr.ErrProtocolNotAvailable
	}
	switch name {
	case btOptRcvMTU:
		if len(opt) < 2 {
			return syserr.ErrInvalidArgument
		}
		s.imtu = binary.LittleEndian.Uint16(opt)
		return nil
	case btOptSndMTU:
		if len(opt) < 2 {
			return syserr.ErrInvalidArgument
		}
		s.omtu = binary.LittleEndian.Uint16(opt)
		return nil
	case btOptFlush, btOptPower, btOptPHY, btOptMode:
		return nil
	default:
		return syserr.ErrProtocolNotAvailable
	}
}
