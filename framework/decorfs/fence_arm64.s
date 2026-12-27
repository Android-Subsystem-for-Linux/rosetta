//go:build (linux || android) && arm64

#include "textflag.h"

TEXT ·memoryFenceReads(SB),NOSPLIT|NOFRAME,$0-0
	DMB $0x9 // ISHLD
	RET

TEXT ·memoryFenceWrites(SB),NOSPLIT|NOFRAME,$0-0
	DMB $0xa // ISHST
	RET
