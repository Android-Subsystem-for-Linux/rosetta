//go:build (linux || android) && amd64

#include "textflag.h"

TEXT ·memoryFenceReads(SB),NOSPLIT|NOFRAME,$0-0
	// x86-64 preserves load-load ordering in hardware; this call acts as a
	// compiler barrier preventing reordering across the read fence.
	RET

TEXT ·memoryFenceWrites(SB),NOSPLIT|NOFRAME,$0-0
	// x86-64 preserves store-store ordering in hardware; this call acts as a
	// compiler barrier preventing reordering across the write fence.
	RET
