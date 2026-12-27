//go:build android && arm64 && cgo

// Package proctitle rewrites the Linux display name of the calling process.
// An employee's AMS component name is fixed for its lifetime, so ps is shown a
// different name through the thread group leader's comm and the original argv
// strings, both of which stay writable inside the process itself.
package proctitle

/*
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// The argv strings live in the process's own stack mapping, outside every Go
// object; only C can write to an address that Go may not build a pointer from.
static int write_argv(uintptr_t address, size_t capacity, const char *name, size_t length) {
	if (length >= capacity) {
		return -1;
	}
	memset((void *)address, 0, capacity);
	memcpy((void *)address, name, length);
	return 0;
}
*/
import "C"

import (
	"fmt"
	"os"
	"strconv"
	"strings"
	"unicode/utf8"
	"unsafe"
)

// commLimit is Linux TASK_COMM_LEN without the trailing NUL.
const commLimit = 15

// argvStart and argvEnd are the indexes of arg_start and arg_end once the
// numeric stat fields are counted from field 3.
const (
	argvStart = 45
	argvEnd   = 46
)

// Set writes name into the leader's comm and into the argv area. A name longer
// than the kernel comm limit is truncated on a UTF-8 rune boundary; argv bounds
// are verified before mutating comm so failures do not leave the two diverged.
func Set(name string) error {
	name = truncate(name)
	start, capacity, err := argvArea()
	if err != nil {
		return err
	}
	if uint64(len(name)) >= capacity {
		return fmt.Errorf(
			"proctitle: %q needs %d bytes, argv area at %d holds %d",
			name, len(name)+1, start, capacity,
		)
	}
	if err := writeComm(name); err != nil {
		return err
	}
	return writeArgv(start, capacity, name)
}

func truncate(name string) string {
	if end := strings.IndexByte(name, 0); end >= 0 {
		name = name[:end]
	}
	if len(name) > commLimit {
		cut := commLimit
		for cut > 0 && !utf8.RuneStart(name[cut]) {
			cut--
		}
		name = name[:cut]
	}
	return name
}

// writeComm targets the leader rather than the caller: prctl(PR_SET_NAME) would
// rename whichever Go or JVM thread runs this, and ps reports the leader.
func writeComm(name string) error {
	path := "/proc/self/task/" + strconv.Itoa(os.Getpid()) + "/comm"
	if err := os.WriteFile(path, []byte(name), 0); err != nil {
		return fmt.Errorf("proctitle: writing %s: %w", path, err)
	}
	return nil
}

func writeArgv(start, capacity uint64, name string) error {
	source := C.CString(name)
	defer C.free(unsafe.Pointer(source))
	if C.write_argv(C.uintptr_t(start), C.size_t(capacity), source, C.size_t(len(name))) != 0 {
		return fmt.Errorf(
			"proctitle: %q needs %d bytes, argv area at %d holds %d",
			name, len(name)+1, start, capacity,
		)
	}
	return nil
}

// argvArea reads the bounds of the original argv strings. Field 2 is the
// parenthesized comm, which may itself contain spaces or ')', so the numeric
// fields start after the last ')'.
func argvArea() (start, capacity uint64, err error) {
	stat, err := os.ReadFile("/proc/self/stat")
	if err != nil {
		return 0, 0, fmt.Errorf("proctitle: reading /proc/self/stat: %w", err)
	}
	text := string(stat)
	fields := strings.Fields(text[strings.LastIndexByte(text, ')')+1:])
	if len(fields) <= argvEnd {
		return 0, 0, fmt.Errorf("proctitle: /proc/self/stat has %d fields", len(fields)+2)
	}
	if start, err = strconv.ParseUint(fields[argvStart], 10, 64); err != nil {
		return 0, 0, fmt.Errorf("proctitle: arg_start %q: %w", fields[argvStart], err)
	}
	if capacity, err = strconv.ParseUint(fields[argvEnd], 10, 64); err != nil {
		return 0, 0, fmt.Errorf("proctitle: arg_end %q: %w", fields[argvEnd], err)
	}
	if start == 0 || capacity <= start {
		return 0, 0, fmt.Errorf("proctitle: argv area %d..%d", start, capacity)
	}
	return start, capacity - start, nil
}
