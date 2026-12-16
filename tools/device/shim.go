package main

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
)

// runShim runs the shim library tests on the device, by default capturing and decoding every
// emitted artifact.
func runShim(t *tool, arguments []string) error {
	set := t.flags("[-release | -binary PATH] [-emission=false] [-env NAME=VALUE]... [-- TEST_ARGS]")
	release := set.Bool("release", false, "build the tests with the release profile")
	binary := set.String("binary", "", "run an already built test executable")
	emission := set.Bool("emission", true, "capture SHIM_EMIT_DIR artifacts and decode them with the NDK LLVM")
	var environment values
	set.Var(&environment, "env", "NAME=VALUE for the test process; repeatable")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	cfg := "android_debug"
	if *release {
		cfg = "android_release"
	}
	tests := t.path(*binary)
	if *binary == "" {
		var err error
		if tests, err = t.bazelBuildSingle(cfg, "//runtime/core/shim:shim_unit_test"); err != nil {
			return err
		}
	}
	if err := t.recordDigests(tests); err != nil {
		return err
	}
	d, err := t.open()
	if err != nil {
		return err
	}
	defer d.close()
	if err := d.push(tests, "tests"); err != nil {
		return err
	}
	if err := t.pushAndroidLibs(d, cfg, "//framework/mimalloc:libmimalloc_so", "//framework/zstd:libzstd_so"); err != nil {
		return err
	}
	argv := []string{"env", "LD_LIBRARY_PATH=" + d.dir}
	if *emission {
		argv = append(argv, "SHIM_EMIT_DIR="+d.path("emission"))
	}
	argv = append(append(argv, environment...), t.taskset([]string{d.path("tests"), "--test-threads=1", "--nocapture"})...)
	code, err := d.runLogged(append(argv, set.Args()...), filepath.Join(t.report, "device.log"))
	if err != nil {
		return err
	}
	if *emission {
		if err := t.retrieveEmission(d, true); err != nil {
			if code != 0 {
				fmt.Fprintf(os.Stderr, "warning: retrieve emission after failure (exit %d): %v\n", code, err)
				return status(code)
			}
			return err
		}
	}
	return status(code)
}

// recordDigests writes the SHA-256 of the executables that ran into the report.
func (t *tool) recordDigests(paths ...string) error {
	var lines strings.Builder
	for _, path := range paths {
		data, err := os.ReadFile(path)
		if err != nil {
			return err
		}
		sum := sha256.Sum256(data)
		fmt.Fprintf(&lines, "%s  %s\n", hex.EncodeToString(sum[:]), path)
	}
	return os.WriteFile(filepath.Join(t.report, "binaries.sha256"), []byte(lines.String()), 0o644)
}

// retrieveEmission keeps the raw artifacts as emission.tar.gz; with inspect it also decodes
// every distinct code blob with the NDK LLVM in a scratch directory.
func (t *tool) retrieveEmission(d *device, inspect bool) error {
	archive := filepath.Join(t.report, "emission.tar.gz")
	if _, err := d.output("shell", quote([]string{"tar", "-czf", d.path("emission.tar.gz"), "-C", d.path("emission"), "."})); err != nil {
		return err
	}
	if err := d.pull("emission.tar.gz", archive); err != nil || !inspect {
		return err
	}
	scratch, err := os.MkdirTemp("", "shim-emission-")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(scratch) }()
	if err := untar(archive, scratch); err != nil {
		return err
	}
	report, err := inspectEmission(scratch)
	if err != nil {
		return err
	}
	return writeJSON(filepath.Join(t.report, "emission-inspection.json"), report)
}

var decodedWord = regexp.MustCompile(`(?m)^\s*[0-9a-f]+:\s+[0-9a-f]{8}\s+`)

type inspection struct {
	DecodedAllWords bool  `json:"llvm_decoded_all_words"`
	RawSVCAbsent    bool  `json:"raw_svc_absent"`
	UniqueBlobs     int   `json:"unique_code_blobs"`
	Rows            []row `json:"rows"`
}

type row struct {
	File         string `json:"file"`
	Instructions int    `json:"instructions"`
}

// inspectEmission requires LLVM to decode every emitted word and finds no raw SVC, which
// the runtime must never execute on behalf of the guest.
func inspectEmission(dir string) (*inspection, error) {
	objcopy, err := resolveRunfile(rlocLLVMObjcopy)
	if err != nil {
		return nil, err
	}
	objdumpBin, err := resolveRunfile(rlocLLVMObjdump)
	if err != nil {
		return nil, err
	}
	paths, err := filepath.Glob(filepath.Join(dir, "*.code"))
	if err != nil {
		return nil, err
	}
	if len(paths) == 0 {
		return nil, fmt.Errorf("no emitted artifacts in %s", dir)
	}
	result := &inspection{DecodedAllWords: true, RawSVCAbsent: true}
	seen := map[string]bool{}
	for _, path := range paths {
		code, err := os.ReadFile(path)
		if err != nil {
			return nil, err
		}
		if len(code)%4 != 0 {
			return nil, fmt.Errorf("%s: %d bytes is not a whole number of instructions", path, len(code))
		}
		result.Rows = append(result.Rows, row{filepath.Base(path), len(code) / 4})
		if seen[string(code)] {
			continue
		}
		seen[string(code)] = true
		for offset := 0; offset < len(code); offset += 4 {
			if word := binary.LittleEndian.Uint32(code[offset:]); word&0xFFE0001F == 0xD4000001 {
				return nil, fmt.Errorf("%s+%#x: raw SVC %#08x", path, offset, word)
			}
		}
		object := strings.TrimSuffix(path, ".code") + ".object"
		if err := run(exec.Command(objcopy, "--input-target=binary",
			"--output-target=elf64-littleaarch64", path, object)); err != nil {
			return nil, err
		}
		// Constant exit slots hold zero literals; decode them word by word as well.
		objdump := exec.Command(objdumpBin, "--disassemble-all",
			"--disassemble-zeroes", "--section=.data", "--triple=aarch64", object)
		var stderr bytes.Buffer
		objdump.Stderr = &stderr
		listing, err := objdump.Output()
		if err != nil {
			return nil, fmt.Errorf("llvm-objdump %s (%s): %w", path, stderr.Bytes(), err)
		}
		if stderr.Len() > 0 {
			return nil, fmt.Errorf("llvm-objdump %s: %s", path, stderr.Bytes())
		}
		if bytes.Contains(listing, []byte("<unknown>")) {
			return nil, fmt.Errorf("%s: LLVM cannot decode an emitted word", path)
		}
		if words := len(decodedWord.FindAll(listing, -1)); words != len(code)/4 {
			return nil, fmt.Errorf("%s: LLVM decoded %d of %d words", path, words, len(code)/4)
		}
	}
	result.UniqueBlobs = len(seen)
	return result, nil
}

func untar(archive, dir string) error {
	file, err := os.Open(archive)
	if err != nil {
		return err
	}
	defer func() { _ = file.Close() }()
	compressed, err := gzip.NewReader(file)
	if err != nil {
		return err
	}
	reader := tar.NewReader(compressed)
	for {
		header, err := reader.Next()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		if header.Typeflag != tar.TypeReg {
			continue
		}
		name := filepath.Join(dir, filepath.Base(header.Name))
		output, err := os.Create(name)
		if err != nil {
			return err
		}
		_, err = io.Copy(output, reader)
		closeErr := output.Close()
		if err != nil {
			return err
		}
		if closeErr != nil {
			return closeErr
		}
	}
}
