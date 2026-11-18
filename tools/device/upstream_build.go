package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

// upstreamBuildScript builds the original syscall tests inside the Linux build container and
// copies them, their auxiliary programs and the guest libraries to /out.
const upstreamBuildScript = `
# Bazel outputs are read-only; replace the previous build instead of copying over it, which
# also drops binaries a release no longer has.
rm -rf /out/bin /out/aux /out/lib /out/lib64
mkdir -p /out/bin /source
tar -xf /source.tar -C /source
cd /source
# The Go SDK has non-ASCII file names: the JVM must treat paths as UTF-8, and the repo
# contents cache, which moves external repositories, stays off.
bazel() {
    command bazel --output_user_root=/tmp/bazel-root \
        --host_jvm_args=-Dsun.jnu.encoding=UTF-8 --host_jvm_args=-Dfile.encoding=UTF-8 "$@"
}
bazel build $TEST_BAZEL_CONFIG --jobs=4 --noshow_progress --repository_cache=/cache/repositories \
    --repo_contents_cache= --repo_env=GOPROXY="$TEST_GOPROXY" \
    //test/syscalls/linux/... //test/cmd/test_app:test_app
find -L bazel-bin/test/syscalls/linux -maxdepth 1 -type f -name "*_test" -executable -exec cp -L {} /out/bin/ \;
bazel query "kind(cc_binary, //test/syscalls/linux/...)" | sed "s|//test/syscalls/linux:||" | sort > /out/targets.txt
bazel query --output=xml --xml:default_values \
    'filter("_runsc_systrap(_overlay)?(_directfs)?(_nftables)?$", //test/syscalls:all)' > /out/upstream-rules.xml
mkdir -p /out/aux
grep -v '_test$' /out/targets.txt | while IFS= read -r name; do
    cp -L "bazel-bin/test/syscalls/linux/$name" "/out/aux/$name"
done
cp -L bazel-bin/test/syscalls/linux/exit_script /out/aux/exit_script
cp -L "$(bazel cquery --output=files //test/cmd/test_app:test_app)" /out/aux/test_app
mkdir -p /out/lib/$TEST_TRIPLET
if [ "$TEST_TRIPLET" = aarch64-linux-gnu ]; then
    cp -L /bin/bash /bin/sleep /out/aux/
    cp -L /lib/ld-linux-aarch64.so.1 /out/lib/
    for lib in libc.so.6 libm.so.6 libstdc++.so.6 libgcc_s.so.1 libtinfo.so.6 \
               libnss_files.so.2 libnss_dns.so.2 libresolv.so.2; do
        cp -L "/lib/$TEST_TRIPLET/$lib" "/out/lib/$TEST_TRIPLET/"
    done
fi
echo "$TEST_TRIPLET: $(find /out/bin -maxdepth 1 -name '*_test' | wc -l) test binaries"
`

// upstreamX64Libraries copies the x86_64 guest libraries from an amd64 container.
const upstreamX64Libraries = `
mkdir -p /out/lib64 /out/lib/x86_64-linux-gnu
cp -L /lib64/ld-linux-x86-64.so.2 /out/lib64/
cp -L /bin/bash /out/aux/bash
for lib in libc.so.6 libm.so.6 libstdc++.so.6 libgcc_s.so.1 libtinfo.so.6 \
           libnss_files.so.2 libnss_dns.so.2 libresolv.so.2; do
    cp -L "/lib/x86_64-linux-gnu/$lib" /out/lib/x86_64-linux-gnu/
done
`

// runUpstreamBuild builds the original syscall test binaries of the fixed release with the
// Bazel version it pins, in a Linux container, and checks the resolved execution policy
// against Bazel's evaluation of the same rules.
func runUpstreamBuild(t *tool, arguments []string) error {
	set := flag.NewFlagSet(t.name, flag.ExitOnError)
	arch := set.String("arch", "arm64", "guest architecture: arm64 or x86_64")
	if err := set.Parse(arguments); err != nil {
		return err
	}
	triplet, config := "aarch64-linux-gnu", ""
	switch *arch {
	case "arm64":
	case "x86_64":
		triplet, config = "x86_64-linux-gnu", "--config=x86_64"
	default:
		return fmt.Errorf("-arch %q is not arm64 or x86_64", *arch)
	}
	gvisor := filepath.Join(t.root, "third_party/gvisor")
	policy, err := loadUpstreamPolicy(gvisor)
	if err != nil {
		return err
	}
	out := filepath.Join(t.root, "tests/build/upstream", *arch)
	cache := filepath.Join(t.root, "tests/build/upstream/cache")
	for _, directory := range []string{filepath.Join(out, "bin"), filepath.Join(out, "lib"), cache} {
		if err := os.MkdirAll(directory, 0o755); err != nil {
			return err
		}
	}
	archive := filepath.Join(cache, "gvisor-"+upstreamCommit+".tar")
	if _, err := os.Stat(archive); err != nil {
		if err := run(exec.Command("git", "-C", gvisor, "archive", upstreamCommit, "-o", archive)); err != nil {
			return err
		}
	}
	bazel, err := downloadBazel(cache)
	if err != nil {
		return err
	}
	proxy, err := exec.Command("go", "env", "GOPROXY").Output()
	if err != nil {
		return err
	}
	if err := upstreamImage("linux/arm64", "rosetta-upstream-baseline:arm64", t.root); err != nil {
		return err
	}
	build := exec.Command("docker", "run", "--rm", "--platform", "linux/arm64",
		"-v", archive+":/source.tar:ro", "-v", bazel+":/usr/local/bin/bazel:ro",
		"-v", cache+":/cache", "-v", out+":/out",
		"-e", "TEST_TRIPLET="+triplet, "-e", "TEST_BAZEL_CONFIG="+config,
		"-e", "TEST_GOPROXY="+strings.TrimSpace(string(proxy)), "-e", "LANG=C.UTF-8", "-e", "LC_ALL=C.UTF-8",
		"rosetta-upstream-baseline:arm64", "bash", "-euo", "pipefail", "-c", upstreamBuildScript)
	build.Stderr = os.Stderr
	if err := run(build); err != nil {
		return err
	}
	if err := policy.verifyBazel(filepath.Join(out, "upstream-rules.xml"), filepath.Join(out, "targets.txt")); err != nil {
		return err
	}
	encoded, err := json.MarshalIndent(policy.freeze(), "", "  ")
	if err != nil {
		return err
	}
	if err := os.WriteFile(filepath.Join(out, "policy.json"), append(encoded, '\n'), 0o644); err != nil {
		return err
	}
	fmt.Printf("Bazel policy verified: %d targets; %d original binaries\n", len(policy.targets), len(policy.binaries))
	if *arch != "x86_64" {
		return nil
	}
	if err := upstreamImage("linux/amd64", "rosetta-upstream-baseline:x86_64", t.root); err != nil {
		return err
	}
	libraries := exec.Command("docker", "run", "--rm", "--platform", "linux/amd64", "-v", out+":/out",
		"rosetta-upstream-baseline:x86_64", "bash", "-euo", "pipefail", "-c", upstreamX64Libraries)
	libraries.Stderr = os.Stderr
	return run(libraries)
}

func upstreamImage(platform, image, root string) error {
	if exec.Command("docker", "image", "inspect", image).Run() == nil {
		return nil
	}
	build := exec.Command("docker", "build", "--platform", platform, "-t", image,
		"-f", filepath.Join(root, "tests/upstream/Dockerfile"), filepath.Join(root, "tests/upstream"))
	build.Stderr = os.Stderr
	return run(build)
}

// downloadBazel fetches the pinned Bazel for linux/arm64 and checks its published SHA-256.
func downloadBazel(cache string) (string, error) {
	name := "bazel-" + upstreamBazel + "-linux-arm64"
	path := filepath.Join(cache, name)
	base := "https://github.com/bazelbuild/bazel/releases/download/" + upstreamBazel + "/"
	for _, file := range []string{name, name + ".sha256"} {
		if _, err := os.Stat(filepath.Join(cache, file)); err == nil {
			continue
		}
		if err := download(base+file, filepath.Join(cache, file)); err != nil {
			return "", err
		}
	}
	published, err := os.ReadFile(path + ".sha256")
	if err != nil {
		return "", err
	}
	binary, err := os.ReadFile(path)
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(binary)
	if fields := strings.Fields(string(published)); len(fields) == 0 || fields[0] != hex.EncodeToString(sum[:]) {
		return "", fmt.Errorf("%s: SHA-256 %x differs from the published %q", path, sum, published)
	}
	return path, os.Chmod(path, 0o755)
}

func download(url, path string) error {
	response, err := http.Get(url)
	if err != nil {
		return err
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return fmt.Errorf("GET %s: %s", url, response.Status)
	}
	partial := path + ".partial"
	file, err := os.Create(partial)
	if err != nil {
		return err
	}
	if _, err := io.Copy(file, response.Body); err != nil {
		file.Close()
		return err
	}
	if err := file.Close(); err != nil {
		return err
	}
	return os.Rename(partial, path)
}
