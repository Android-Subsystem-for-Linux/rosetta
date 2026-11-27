//go:build arm64

package systrap

import (
	"fmt"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap/stubfilter"
	"gvisor.dev/gvisor/pkg/seccomp/precompiledseccomp"
)

// The go branch generates this file on amd64 only, so its bytecode checks
// AUDIT_ARCH_X86_64. The arm64 copy precompiles the same stubfilter programs
// once, on first use.
var precompiledPrograms = sync.OnceValues(stubfilter.PrecompiledPrograms)

// GetPrecompiled returns the precompiled program for the given name,
// and whether that program name exists.
func GetPrecompiled(programName string) (precompiledseccomp.Program, bool) {
	programs, err := precompiledPrograms()
	if err != nil {
		panic(fmt.Sprintf("cannot precompile stub filters: %v", err))
	}
	for _, program := range programs {
		if program.Name == programName {
			return program, true
		}
	}
	return precompiledseccomp.Program{}, false
}
