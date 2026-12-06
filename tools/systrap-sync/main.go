// Command systrap-sync keeps runtime/core/sentry/pkg/sentry/platform/systrap, the arm64 copy of
// upstream systrap that departs from it only at the hosted seams, in step with
// the same directory of 3rdparty/gvisor, which the patch series never touches.
//
//	bazel run //tools/systrap-sync -- diff            print every departure of the copy for review
//	bazel run //tools/systrap-sync -- merge OLD NEW   three-way merge upstream OLD→NEW into the copy
//
// Upstream imports are rewritten to the copy's module path before comparing; the
// copy keeps them in gofmt order, so a few import lines show up as moved. amd64
// files are not part of the copy.
package main

import (
	"archive/tar"
	"bytes"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"strings"
)

const (
	tree           = "pkg/sentry/platform/systrap"
	upstreamImport = "gvisor.dev/gvisor/" + tree
	copyImport     = "github.com/Android-Subsystem-for-Linux/rosetta/core/" + tree
)

func main() {
	root := os.Getenv("BUILD_WORKSPACE_DIRECTORY")
	if root == "" {
		var err error
		if root, err = filepath.Abs("../.."); err != nil {
			fail(err)
		}
	}
	work, err := os.MkdirTemp("", "systrap-sync-")
	if err != nil {
		fail(err)
	}
	s := syncer{gvisor: filepath.Join(root, "3rdparty/gvisor"), copy: filepath.Join(root, "runtime/core/sentry", tree), work: work}
	args := os.Args[1:]
	switch {
	case len(args) == 1 && args[0] == "diff":
		err = s.diff()
	case len(args) == 3 && args[0] == "merge":
		err = s.merge(args[1], args[2])
	default:
		fmt.Fprintln(os.Stderr, "usage: bazel run //tools/systrap-sync -- diff | merge OLD NEW")
		err = exitCode(2)
	}
	os.RemoveAll(work)
	if err != nil {
		fail(err)
	}
}

func fail(err error) {
	if code, ok := err.(exitCode); ok {
		os.Exit(int(code))
	}
	fmt.Fprintln(os.Stderr, "systrap-sync:", err)
	os.Exit(1)
}

type exitCode int

func (e exitCode) Error() string { return fmt.Sprintf("exit status %d", int(e)) }

type syncer struct {
	gvisor, copy, work string
}

// export writes the systrap directory of an upstream commit to work/name with
// the copy's import path, leaving out amd64 files.
func (s syncer) export(commit, name string) (string, error) {
	archive := exec.Command("git", "-C", s.gvisor, "archive", commit, tree)
	archive.Stderr = os.Stderr
	out, err := archive.StdoutPipe()
	if err != nil {
		return "", err
	}
	if err := archive.Start(); err != nil {
		return "", err
	}
	dir := filepath.Join(s.work, name)
	reader := tar.NewReader(out)
	for {
		header, err := reader.Next()
		if err == io.EOF {
			break
		}
		if err != nil {
			return "", err
		}
		base := path.Base(header.Name)
		if header.Typeflag != tar.TypeReg || strings.Contains(base, "_amd64") || strings.Contains(base, ".amd64.") {
			continue
		}
		data, err := io.ReadAll(reader)
		if err != nil {
			return "", err
		}
		if strings.HasSuffix(base, ".go") {
			data = bytes.ReplaceAll(data, []byte(upstreamImport), []byte(copyImport))
		}
		target := filepath.Join(dir, filepath.FromSlash(strings.TrimPrefix(header.Name, tree+"/")))
		if err := os.MkdirAll(filepath.Dir(target), 0o755); err != nil {
			return "", err
		}
		if err := os.WriteFile(target, data, header.FileInfo().Mode().Perm()); err != nil {
			return "", err
		}
	}
	return dir, archive.Wait()
}

// diff prints the copy's departures from the upstream directory of the current
// submodule commit.
func (s syncer) diff() error {
	if _, err := s.export("HEAD", "upstream"); err != nil {
		return err
	}
	command := exec.Command("git", "diff", "--no-index", "--no-prefix", "--", "upstream", s.copy)
	command.Dir = s.work
	command.Stderr = os.Stderr
	out, err := command.Output()
	var exit *exec.ExitError
	if errors.As(err, &exit) && exit.ExitCode() == 1 {
		err = nil // differences found
	}
	if err != nil {
		return err
	}
	// git prints absolute paths without the leading slash.
	copyPath := strings.TrimPrefix(s.copy, "/") + "/"
	_, err = os.Stdout.Write(bytes.ReplaceAll(out, []byte(copyPath), []byte("runtime/core/sentry/"+tree+"/")))
	return err
}

// merge applies the upstream changes between two commits to the copy file by
// file. Added and deleted upstream files are only reported, since whether they
// belong to the arm64 copy is a review decision.
func (s syncer) merge(from, to string) error {
	oldDir, err := s.export(from, "old")
	if err != nil {
		return err
	}
	newDir, err := s.export(to, "new")
	if err != nil {
		return err
	}
	conflicts := 0
	err = filepath.WalkDir(newDir, func(file string, entry fs.DirEntry, err error) error {
		if err != nil || entry.IsDir() {
			return err
		}
		relative, err := filepath.Rel(newDir, file)
		if err != nil {
			return err
		}
		ours := filepath.Join(s.copy, relative)
		if _, err := os.Stat(ours); errors.Is(err, fs.ErrNotExist) {
			fmt.Printf("upstream added: %s (add it by hand if it belongs to the arm64 copy)\n", relative)
			return nil
		}
		base := filepath.Join(oldDir, relative)
		if _, err := os.Stat(base); errors.Is(err, fs.ErrNotExist) {
			base = os.DevNull
		}
		merged, conflict, err := mergeFile(ours, base, file, from, to)
		switch {
		case err != nil:
			return fmt.Errorf("%s: %w", relative, err)
		case conflict != "":
			fmt.Printf("conflicts: %s (%s)\n", relative, conflict)
			conflicts++
		case merged:
			fmt.Println("merged:", relative)
		}
		return nil
	})
	if err != nil {
		return err
	}
	err = filepath.WalkDir(oldDir, func(file string, entry fs.DirEntry, err error) error {
		if err != nil || entry.IsDir() {
			return err
		}
		relative, err := filepath.Rel(oldDir, file)
		if err != nil {
			return err
		}
		if _, err := os.Stat(filepath.Join(newDir, relative)); errors.Is(err, fs.ErrNotExist) {
			fmt.Printf("upstream deleted: %s (handle by hand)\n", relative)
		}
		return nil
	})
	if err != nil {
		return err
	}
	if conflicts != 0 {
		return exitCode(1)
	}
	return nil
}

// mergeFile brings the upstream change base→theirs into ours. merged reports that
// ours changed; conflict, when set, says why ours needs a manual resolution.
func mergeFile(ours, base, theirs, from, to string) (merged bool, conflict string, err error) {
	var contents [3][]byte
	for i, name := range []string{ours, base, theirs} {
		if contents[i], err = os.ReadFile(name); err != nil {
			return false, "", err
		}
	}
	mine, original, upstream := contents[0], contents[1], contents[2]
	switch {
	case bytes.Equal(original, upstream), bytes.Equal(mine, upstream):
		return false, "", nil
	case bytes.Equal(mine, original):
		info, err := os.Stat(ours)
		if err != nil {
			return false, "", err
		}
		return true, "", os.WriteFile(ours, upstream, info.Mode().Perm())
	case bytes.IndexByte(mine, 0) >= 0 || bytes.IndexByte(upstream, 0) >= 0:
		return false, "binary changed on both sides", nil
	}
	command := exec.Command("git", "merge-file", "-L", "copy", "-L", from, "-L", to, ours, base, theirs)
	command.Stderr = os.Stderr
	err = command.Run()
	var exit *exec.ExitError
	switch {
	case err == nil:
		return true, "", nil
	case errors.As(err, &exit) && exit.ExitCode() > 0 && exit.ExitCode() < 128:
		return true, fmt.Sprintf("%d hunks", exit.ExitCode()), nil
	}
	return false, "", fmt.Errorf("git merge-file: %w", err)
}
