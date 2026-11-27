package main

import (
	"flag"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"sort"
	"strings"
)

// cpubenchSources pins the public benchmark sources: file name, address and SHA-256.
var cpubenchSources = []struct{ name, url, sha256 string }{
	{"coremark.tar.gz", "https://codeload.github.com/eembc/coremark/tar.gz/1f483d5b8316753a742cbf5590caf5bd0a4e4777",
		"4067e7f260218df13f2875d8f821a8ff32a84153c6e0759d7c89f96c0a8bf987"},
	{"scimark2_1c.zip", "https://math.nist.gov/scimark2/scimark2_1c.zip",
		"223464cd7e90b4c22e2af08dbae6f6faa33e65b01e1c58e5a176837bc67958be"},
	{"7z2600-src.tar.xz", "https://www.7-zip.org/a/7z2600-src.tar.xz",
		"3e596155744af055a77fc433c703d54e3ea9212246287b5b1436a6beac060f16"},
	{"sqlite-amalgamation-3540100.zip", "https://www.sqlite.org/2026/sqlite-amalgamation-3540100.zip",
		"0a9c8e34352dad46006aa82836d5383bff9dc6bc9ce5a60553c05aa30e6ad1f9"},
	{"speedtest1.c", "https://raw.githubusercontent.com/sqlite/sqlite/version-3.54.1/test/speedtest1.c",
		"bcb4a3123b60db648e748837f5c46092e23a3b35d970f7da5e62c42809f18185"},
}

// Both ISAs link the oldest glibc symbol versions, so the native control and shim A64 load the
// same Debian glibc.
var (
	cpubenchTargets  = map[string]string{"aarch64": "aarch64-linux-gnu.2.17", "x86_64": "x86_64-linux-gnu.2.17"}
	cpubenchPrograms = []string{"coremark", "scimark2", "7zz", "speedtest1"}
)

const cpubenchFlags = "-mcpu=baseline -O2"

type cpubenchBuild struct {
	t                         *tool
	zig, build, sources, logs string
	commands                  map[string][]string
}

// runCPUBenchBuild fetches the pinned sources and builds the four programs for both ISAs,
// plus one guest rootfs per ISA.
func runCPUBenchBuild(t *tool, arguments []string) error {
	set := flag.NewFlagSet(t.name, flag.ExitOnError)
	zig := set.String("zig", "zig", "Zig compiler")
	if err := set.Parse(arguments); err != nil {
		return err
	}
	build := filepath.Join(t.root, "tests/build/cpubench")
	c := &cpubenchBuild{t: t, zig: *zig, build: build, sources: filepath.Join(build, "src"),
		logs: filepath.Join(build, "logs"), commands: map[string][]string{}}
	reference := filepath.Join(t.root, "tests/build/box64bench/native-reference")
	if _, err := os.Stat(filepath.Join(reference, "identity.json")); err != nil {
		return fmt.Errorf("missing %s; run ./gradlew device --args='box64bench-build ...' first", reference)
	}
	if err := c.fetch(); err != nil {
		return err
	}
	for _, directory := range []string{c.sources, filepath.Join(build, "bin"), filepath.Join(build, "objects")} {
		if err := os.RemoveAll(directory); err != nil {
			return err
		}
	}
	for _, directory := range []string{filepath.Join(build, "bin"), c.logs} {
		if err := os.MkdirAll(directory, 0o755); err != nil {
			return err
		}
	}
	if err := c.extract(); err != nil {
		return err
	}
	for _, isa := range []string{"aarch64", "x86_64"} {
		if err := c.compile(isa); err != nil {
			return err
		}
	}
	if err := c.rootfs(reference); err != nil {
		return err
	}
	return c.identity(reference)
}

func (c *cpubenchBuild) fetch() error {
	downloads := filepath.Join(c.build, "downloads")
	if err := os.MkdirAll(downloads, 0o755); err != nil {
		return err
	}
	for _, source := range cpubenchSources {
		path := filepath.Join(downloads, source.name)
		if _, err := os.Stat(path); err != nil {
			if err := download(source.url, path); err != nil {
				return err
			}
		}
		if sum, _ := fileDigest(path); sum != source.sha256 {
			return fmt.Errorf("%s: SHA-256 %s differs from the pinned %s", path, sum, source.sha256)
		}
	}
	return nil
}

// extract unpacks every archive into src/NAME without its single top-level directory.
func (c *cpubenchBuild) extract() error {
	for archive, name := range map[string]string{"coremark.tar.gz": "coremark", "scimark2_1c.zip": "scimark2",
		"7z2600-src.tar.xz": "7zip", "sqlite-amalgamation-3540100.zip": "sqlite"} {
		destination := filepath.Join(c.sources, name)
		if err := os.MkdirAll(destination, 0o755); err != nil {
			return err
		}
		if err := run(exec.Command("tar", "-xf", filepath.Join(c.build, "downloads", archive), "-C", destination)); err != nil {
			return err
		}
		entries, err := os.ReadDir(destination)
		if err != nil {
			return err
		}
		if len(entries) == 1 && entries[0].IsDir() {
			top := filepath.Join(destination, entries[0].Name())
			inner, err := os.ReadDir(top)
			if err != nil {
				return err
			}
			for _, entry := range inner {
				if err := os.Rename(filepath.Join(top, entry.Name()), filepath.Join(destination, entry.Name())); err != nil {
					return err
				}
			}
			if err := os.Remove(top); err != nil {
				return err
			}
		}
	}
	speedtest, err := os.ReadFile(filepath.Join(c.build, "downloads", "speedtest1.c"))
	if err != nil {
		return err
	}
	return os.WriteFile(filepath.Join(c.sources, "sqlite", "speedtest1.c"), speedtest, 0o644)
}

func (c *cpubenchBuild) run(label, directory string, argv ...string) error {
	c.commands[label] = argv
	log, err := os.Create(filepath.Join(c.logs, label+".log"))
	if err != nil {
		return err
	}
	defer log.Close()
	command := exec.Command(argv[0], argv[1:]...)
	command.Dir, command.Stdout, command.Stderr = directory, log, log
	command.Env = append(os.Environ(), "ZIG_GLOBAL_CACHE_DIR="+filepath.Join(c.t.root, "tests/build/zig-cache"))
	if err := command.Run(); err != nil {
		return fmt.Errorf("%s: %w; see %s", label, err, log.Name())
	}
	return nil
}

func (c *cpubenchBuild) compile(isa string) error {
	// Clipped, so that every append below copies instead of sharing the spare capacity.
	cc := slices.Clip(append([]string{c.zig, "cc", "-target", cpubenchTargets[isa]}, strings.Fields(cpubenchFlags)...))
	output := func(program string) string { return filepath.Join(c.build, "bin", program+"-"+isa) }
	glob := func(directory, pattern string) []string {
		matches, _ := filepath.Glob(filepath.Join(directory, pattern))
		for i := range matches {
			matches[i] = filepath.Base(matches[i])
		}
		sort.Strings(matches)
		return matches
	}
	coremark := filepath.Join(c.sources, "coremark")
	arguments := append(append(cc, "-I.", "-Iposix", "-DPERFORMANCE_RUN=1", `-DFLAGS_STR="`+cpubenchFlags+`"`),
		glob(coremark, "core_*.c")...)
	if err := c.run("coremark-"+isa, coremark, append(arguments, "posix/core_portme.c", "-o", output("coremark"))...); err != nil {
		return err
	}
	scimark := filepath.Join(c.sources, "scimark2")
	if err := c.run("scimark2-"+isa, scimark, append(append(cc, glob(scimark, "*.c")...), "-lm", "-o", output("scimark2"))...); err != nil {
		return err
	}
	// A single-threaded benchmark needs neither SQLite's mutexes nor dynamic extensions, so it
	// does not depend on libpthread or libdl.
	if err := c.run("speedtest1-"+isa, filepath.Join(c.sources, "sqlite"), append(cc, "-DSQLITE_THREADSAFE=0",
		"-DSQLITE_OMIT_LOAD_EXTENSION", "-I.", "speedtest1.c", "sqlite3.c", "-lm", "-o", output("speedtest1"))...); err != nil {
		return err
	}
	// 7-Zip's -Werror warning set targets GCC; Clang's extra warnings do not change the code.
	objects := filepath.Join(c.build, "objects", "7zip-"+isa)
	prefix := func(tool string) string {
		return strings.Join([]string{c.zig, tool, "-target", cpubenchTargets[isa], "-mcpu=baseline"}, " ")
	}
	if err := c.run("7zz-"+isa, filepath.Join(c.sources, "7zip/CPP/7zip/Bundles/Alone2"), "make",
		fmt.Sprintf("-j%d", runtime.NumCPU()), "-f", "../../cmpl_gcc.mak", "O="+objects, "CFLAGS_WARN_WALL=",
		"CFLAGS_WARN=", "CC="+prefix("cc"), "CXX="+prefix("c++")); err != nil {
		return err
	}
	data, err := os.ReadFile(filepath.Join(objects, "7zz"))
	if err != nil {
		return err
	}
	return os.WriteFile(output("7zz"), data, 0o755)
}

// rootfs lays out the programs as /cpu/NAME; shim A64 loads the native control's glibc, and x64
// library calls reach the A64 libraries through xta64.
func (c *cpubenchBuild) rootfs(reference string) error {
	for isa, name := range map[string]string{"aarch64": "rootfs-a64", "x86_64": "rootfs-x64"} {
		root := filepath.Join(c.build, name)
		if err := os.RemoveAll(root); err != nil {
			return err
		}
		if err := os.MkdirAll(filepath.Join(root, "cpu"), 0o755); err != nil {
			return err
		}
		for _, program := range cpubenchPrograms {
			data, err := os.ReadFile(filepath.Join(c.build, "bin", program+"-"+isa))
			if err != nil {
				return err
			}
			if err := os.WriteFile(filepath.Join(root, "cpu", program), data, 0o755); err != nil {
				return err
			}
		}
	}
	return run(exec.Command("cp", "-R", filepath.Join(reference, "lib"), filepath.Join(c.build, "rootfs-a64/lib")))
}

func (c *cpubenchBuild) identity(reference string) error {
	sources := map[string]map[string]string{}
	for _, source := range cpubenchSources {
		sources[source.name] = map[string]string{"url": source.url, "sha256": source.sha256}
	}
	version, err := exec.Command(c.zig, "version").Output()
	if err != nil {
		return err
	}
	binaries := map[string]string{}
	entries, err := os.ReadDir(filepath.Join(c.build, "bin"))
	if err != nil {
		return err
	}
	for _, entry := range entries {
		if binaries[entry.Name()], err = fileDigest(filepath.Join(c.build, "bin", entry.Name())); err != nil {
			return err
		}
	}
	var native any
	if err := readJSON(filepath.Join(reference, "identity.json"), &native); err != nil {
		return err
	}
	identity := map[string]any{"sources": sources, "zig": strings.TrimSpace(string(version)),
		"targets": cpubenchTargets, "commands": c.commands, "binaries": binaries, "native_reference": native}
	fmt.Println(filepath.Join(c.build, "identity.json"))
	return writeJSON(filepath.Join(c.build, "identity.json"), identity)
}
