//go:build linux || android

package bluetooth

import (
	"bytes"
	"encoding/binary"
	"testing"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/syserr"
)

const testBDAddrLEPublic = 0x01

func TestSockAddrParsing(t *testing.T) {
	hciBytes := make([]byte, sockAddrHCISize)
	binary.LittleEndian.PutUint16(hciBytes[0:2], linux.AF_BLUETOOTH)
	binary.LittleEndian.PutUint16(hciBytes[2:4], hciDevNone)
	binary.LittleEndian.PutUint16(hciBytes[4:6], hciChannelControl)
	hci, serr := parseSockAddrHCI(hciBytes)
	if serr != nil || hci.dev != hciDevNone || hci.channel != hciChannelControl {
		t.Fatalf("parseSockAddrHCI = (%+v, %v)", hci, serr)
	}
	rawHCI, rawHCILen := hci.toRawSockAddr()
	gotHCI := make([]byte, rawHCI.SizeBytes())
	rawHCI.MarshalUnsafe(gotHCI)
	if rawHCILen != sockAddrHCISize || !bytes.Equal(gotHCI, hciBytes) {
		t.Fatalf("hci.toRawSockAddr = (%x, %d), want (%x, %d)", gotHCI, rawHCILen, hciBytes, sockAddrHCISize)
	}
	if _, serr := parseSockAddrHCI([]byte{0, 0}); serr != syserr.ErrInvalidArgument {
		t.Fatalf("short HCI sockaddr = %v, want EINVAL", serr)
	}

	l2Bytes := make([]byte, sockAddrL2Size)
	binary.LittleEndian.PutUint16(l2Bytes[0:2], linux.AF_BLUETOOTH)
	binary.LittleEndian.PutUint16(l2Bytes[2:4], 0x0081)
	copy(l2Bytes[4:10], []byte{1, 2, 3, 4, 5, 6})
	binary.LittleEndian.PutUint16(l2Bytes[10:12], 4)
	l2Bytes[12] = testBDAddrLEPublic
	l2, serr := parseSockAddrL2(l2Bytes)
	if serr != nil || l2.psm != 0x0081 || l2.cid != 4 || l2.bdAddrType != testBDAddrLEPublic {
		t.Fatalf("parseSockAddrL2 = (%+v, %v)", l2, serr)
	}
	rawL2, rawL2Len := l2.toRawSockAddr()
	gotL2 := make([]byte, rawL2.SizeBytes())
	rawL2.MarshalUnsafe(gotL2)
	if rawL2Len != sockAddrL2Size || !bytes.Equal(gotL2, l2Bytes) {
		t.Fatalf("l2.toRawSockAddr = (%x, %d), want (%x, %d)", gotL2, rawL2Len, l2Bytes, sockAddrL2Size)
	}

	rcBytes := make([]byte, sockAddrRCSize)
	binary.LittleEndian.PutUint16(rcBytes[0:2], linux.AF_BLUETOOTH)
	copy(rcBytes[2:8], []byte{6, 5, 4, 3, 2, 1})
	rcBytes[8] = 3
	rc, serr := parseSockAddrRC(rcBytes)
	if serr != nil || rc.channel != 3 || rc.bdAddr != [6]byte{6, 5, 4, 3, 2, 1} {
		t.Fatalf("parseSockAddrRC = (%+v, %v)", rc, serr)
	}
	rawRC, rawRCLen := rc.toRawSockAddr()
	gotRC := make([]byte, rawRC.SizeBytes())
	rawRC.MarshalUnsafe(gotRC)
	if rawRCLen != sockAddrRCSize || !bytes.Equal(gotRC, rcBytes) {
		t.Fatalf("rc.toRawSockAddr = (%x, %d), want (%x, %d)", gotRC, rawRCLen, rcBytes, sockAddrRCSize)
	}
}
