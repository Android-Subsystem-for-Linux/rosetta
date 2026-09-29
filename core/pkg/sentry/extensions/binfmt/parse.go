package binfmt

import (
	"bytes"
	"strconv"
	"strings"

	"gvisor.dev/gvisor/pkg/errors/linuxerr"
)

const maxRegistration = 1920

// ParseRegistration reads the binfmt_misc register file's wire format.
func ParseRegistration(data []byte) (Rule, error) {
	if len(data) < 11 || len(data) > maxRegistration {
		return Rule{}, linuxerr.EINVAL
	}
	sep := data[0]
	fields := bytes.SplitN(data[1:], []byte{sep}, 7)
	if len(fields) != 7 {
		return Rule{}, linuxerr.EINVAL
	}
	name, typ, offset, pattern, mask, interpreter, flags :=
		fields[0], fields[1], fields[2], fields[3], fields[4], fields[5], fields[6]
	if len(name) == 0 || bytes.Equal(name, []byte(".")) || bytes.Equal(name, []byte("..")) ||
		bytes.ContainsAny(name, "/\x00") || len(interpreter) == 0 || bytes.IndexByte(interpreter, 0) >= 0 {
		return Rule{}, linuxerr.EINVAL
	}
	rule := Rule{Name: string(name), Interpreter: string(interpreter)}
	switch string(typ) {
	case "M":
		rule.Kind = Magic
		if len(offset) > 0 {
			n, err := strconv.ParseUint(string(offset), 10, 16)
			if err != nil {
				return Rule{}, linuxerr.EINVAL
			}
			rule.Offset = int(n)
		}
		var err error
		rule.Pattern, err = unescape(pattern)
		if err != nil {
			return Rule{}, err
		}
		if len(mask) > 0 {
			rule.Mask, err = unescape(mask)
			if err != nil {
				return Rule{}, err
			}
		}
		if len(rule.Pattern) == 0 || len(rule.Pattern) > 256 ||
			rule.Offset > 256-len(rule.Pattern) ||
			(rule.Mask != nil && len(rule.Mask) != len(rule.Pattern)) {
			return Rule{}, linuxerr.EINVAL
		}
	case "E":
		rule.Kind = Extension
		if len(pattern) == 0 || bytes.ContainsAny(pattern, "/\x00") {
			return Rule{}, linuxerr.EINVAL
		}
		rule.Pattern = append([]byte(nil), pattern...)
	default:
		return Rule{}, linuxerr.EINVAL
	}
	flags = bytes.TrimSuffix(flags, []byte("\n"))
	for _, flag := range flags {
		switch flag {
		case 'P':
			rule.PreserveArgv0 = true
		case 'O':
			rule.OpenBinary = true
		case 'C':
			rule.Credentials = true
			rule.OpenBinary = true
		case 'F':
			rule.FixedInterpreter = true
		default:
			return Rule{}, linuxerr.EINVAL
		}
	}
	return rule, nil
}

// ParseCommand accepts the three Linux binfmt_misc administration commands.
// A zero return means an empty write.
func ParseCommand(data []byte) (int, error) {
	if len(data) > 3 {
		return 0, linuxerr.EINVAL
	}
	data = bytes.TrimSuffix(data, []byte("\n"))
	switch string(data) {
	case "":
		return 0, nil
	case "0":
		return 1, nil
	case "1":
		return 2, nil
	case "-1":
		return 3, nil
	default:
		return 0, linuxerr.EINVAL
	}
}

func unescape(data []byte) ([]byte, error) {
	out := make([]byte, 0, len(data))
	for i := 0; i < len(data); i++ {
		if data[i] == 0 {
			break
		}
		if data[i] == '\\' && i+1 < len(data) && data[i+1] == 'x' {
			if i+3 >= len(data) || !isHex(data[i+2]) || !isHex(data[i+3]) {
				return nil, linuxerr.EINVAL
			}
			out = append(out, hex(data[i+2])<<4|hex(data[i+3]))
			i += 3
			continue
		}
		out = append(out, data[i])
	}
	return out, nil
}

func isHex(b byte) bool { return strings.ContainsRune("0123456789abcdefABCDEF", rune(b)) }

func hex(b byte) byte {
	switch {
	case b >= '0' && b <= '9':
		return b - '0'
	case b >= 'a' && b <= 'f':
		return b - 'a' + 10
	default:
		return b - 'A' + 10
	}
}
