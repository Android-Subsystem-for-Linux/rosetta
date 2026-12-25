//go:build linux || android

package boot

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"path"
	"path/filepath"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/fsimpl/hostfonts"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

const (
	fontsAnnotation           = "dev.asl.fonts"
	guestFontconfigFileEnv    = "FONTCONFIG_FILE=" + mountspec.FontsConfigPath
	androidUpdatedFontsPrefix = "/data/fonts/files/"
)

// HostFontImage identifies one read-only EROFS font asset contributed by the
// host application (via the HostFontImage SPI) and mounted at
// /mnt/asl/opt/fonts/host/<ID>.
type HostFontImage struct {
	ID        string `json:"id"`
	ImageName string `json:"image_name"`
}

// ParseHostFontImagesJSON decodes and validates the JSON array passed from
// Kotlin HostFontImageRegistry into Sentry Boot.
func ParseHostFontImagesJSON(raw string) ([]HostFontImage, error) {
	if strings.TrimSpace(raw) == "" {
		return nil, nil
	}
	var images []HostFontImage
	if err := json.Unmarshal([]byte(raw), &images); err != nil {
		return nil, fmt.Errorf("boot: 解析宿主机字体镜像清单: %w", err)
	}
	return validateHostFontImages(images)
}

func validateHostFontImages(images []HostFontImage) ([]HostFontImage, error) {
	if len(images) == 0 {
		return nil, nil
	}
	seen := make(map[string]struct{}, len(images))
	out := make([]HostFontImage, 0, len(images))
	for _, img := range images {
		if !validFontImageID(img.ID) {
			return nil, fmt.Errorf("boot: 非法宿主机字体镜像 ID %q", img.ID)
		}
		if _, dup := seen[img.ID]; dup {
			return nil, fmt.Errorf("boot: 重复宿主机字体镜像 ID %q", img.ID)
		}
		if !validFontAssetName(img.ImageName) {
			return nil, fmt.Errorf("boot: 非法宿主机字体镜像路径 %q", img.ImageName)
		}
		seen[img.ID] = struct{}{}
		out = append(out, img)
	}
	slices.SortFunc(out, func(a, b HostFontImage) int {
		return strings.Compare(a.ID, b.ID)
	})
	return out, nil
}

func validFontImageID(id string) bool {
	if id == "" || id == "." || id == ".." {
		return false
	}
	for i := range len(id) {
		c := id[i]
		if (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
			(c >= '0' && c <= '9') || c == '.' || c == '_' || c == '-' {
			continue
		}
		return false
	}
	return true
}

func validFontAssetName(name string) bool {
	if name == "" || strings.HasPrefix(name, "/") || strings.ContainsAny(name, "\\\x00") {
		return false
	}
	clean := path.Clean(name)
	return clean == name && clean != "." && clean != ".." && !strings.HasPrefix(clean, "../")
}

// fontsEnabled reports whether shared host/system fonts should be mounted and
// configured for spec. Explicit dev.asl.fonts=("true"|"false") takes
// precedence; when unset, graphics containers auto-enable fonts.
func fontsEnabled(spec *specs.Spec) (bool, error) {
	if spec == nil {
		return false, nil
	}
	if raw, ok := spec.Annotations[fontsAnnotation]; ok {
		switch raw {
		case "true":
			return true, nil
		case "false":
			return false, nil
		default:
			return false, fmt.Errorf("boot: %s must be \"true\" or \"false\", got %q", fontsAnnotation, raw)
		}
	}
	return spec.Annotations[graphicsAnnotation] == "true" || spec.Annotations[virtgpuSocketAnnotation] != "", nil
}

type hostDevIno struct {
	dev uint64
	ino uint64
}

// collectSystemFontEntries filters raw host font file paths to readable regular
// files, deduplicates by (dev, ino), prioritizes Android /data/fonts/files/
// updates for unsuffixed basenames, and resolves basename collisions
// deterministically via a short SHA-256 suffix.
func collectSystemFontEntries(rawPaths []string) []hostfonts.FontEntry {
	cleaned := make([]string, 0, len(rawPaths))
	seenPath := make(map[string]struct{}, len(rawPaths))
	for _, raw := range rawPaths {
		if raw == "" || strings.ContainsRune(raw, 0) {
			continue
		}
		clean := filepath.Clean(raw)
		if !filepath.IsAbs(clean) {
			continue
		}
		if _, dup := seenPath[clean]; dup {
			continue
		}
		seenPath[clean] = struct{}{}
		cleaned = append(cleaned, clean)
	}
	slices.SortFunc(cleaned, compareSystemFontPaths)

	seenInode := make(map[hostDevIno]struct{}, len(cleaned))
	usedNames := make(map[string]struct{}, len(cleaned))
	entries := make([]hostfonts.FontEntry, 0, len(cleaned))
	for _, hostPath := range cleaned {
		base := filepath.Base(hostPath)
		if base == "" || base == "." || base == ".." || strings.ContainsAny(base, "/\x00") {
			continue
		}
		var st unix.Stat_t
		if err := unix.Stat(hostPath, &st); err != nil {
			continue
		}
		if st.Mode&unix.S_IFMT != unix.S_IFREG || st.Size < 0 {
			continue
		}
		if err := unix.Access(hostPath, unix.R_OK); err != nil {
			continue
		}
		key := hostDevIno{dev: st.Dev, ino: st.Ino}
		if _, dup := seenInode[key]; dup {
			continue
		}
		seenInode[key] = struct{}{}
		name := allocateFontEntryName(base, hostPath, usedNames)
		entries = append(entries, hostfonts.FontEntry{
			Name:        name,
			HostPath:    hostPath,
			Size:        uint64(st.Size),
			ModTimeNsec: st.Mtim.Nano(),
		})
	}
	slices.SortFunc(entries, func(a, b hostfonts.FontEntry) int {
		return strings.Compare(a.Name, b.Name)
	})
	return entries
}

func compareSystemFontPaths(a, b string) int {
	aUpdated := strings.HasPrefix(a, androidUpdatedFontsPrefix)
	bUpdated := strings.HasPrefix(b, androidUpdatedFontsPrefix)
	if aUpdated != bUpdated {
		if aUpdated {
			return -1
		}
		return 1
	}
	return strings.Compare(a, b)
}

func allocateFontEntryName(base, hostPath string, used map[string]struct{}) string {
	if _, exists := used[base]; !exists {
		used[base] = struct{}{}
		return base
	}
	sum := sha256.Sum256([]byte(hostPath))
	shortHash := hex.EncodeToString(sum[:4])
	ext := path.Ext(base)
	stem := strings.TrimSuffix(base, ext)
	candidate := base + "-" + shortHash
	if stem != "" {
		candidate = stem + "-" + shortHash + ext
	}
	for suffix := 2; ; suffix++ {
		if _, exists := used[candidate]; !exists {
			used[candidate] = struct{}{}
			return candidate
		}
		if stem != "" {
			candidate = fmt.Sprintf("%s-%s-%d%s", stem, shortHash, suffix, ext)
		} else {
			candidate = fmt.Sprintf("%s-%s-%d", base, shortHash, suffix)
		}
	}
}

func renderFontsConf(hasSystem bool, hostImageIDs []string) string {
	var b strings.Builder
	b.WriteString("<?xml version=\"1.0\"?>\n")
	b.WriteString("<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">\n")
	b.WriteString("<fontconfig>\n")
	b.WriteString("  <include ignore_missing=\"yes\">/etc/fonts/fonts.conf</include>\n")
	for _, id := range hostImageIDs {
		dir := mountspec.FontsHostMountPath + "/" + id
		fmt.Fprintf(&b, "  <dir>%s</dir>\n", dir)
		fmt.Fprintf(&b, "  <include ignore_missing=\"yes\">%s/conf.d</include>\n", dir)
	}
	if hasSystem {
		fmt.Fprintf(&b, "  <dir>%s</dir>\n", mountspec.FontsSystemMountPath)
	}
	b.WriteString("  <cachedir prefix=\"xdg\">fontconfig</cachedir>\n")
	b.WriteString("  <cachedir>/tmp/fontconfig-cache</cachedir>\n")
	b.WriteString("</fontconfig>\n")
	return b.String()
}

func (r *Runtime) ensureSystemFontsMountLocked() (*vfs.Mount, error) {
	if r.fontsSystemChecked {
		return r.fontsMount, nil
	}
	var entries []hostfonts.FontEntry
	if r.hostSystemFontsSet {
		entries = r.hostSystemFonts
	} else {
		entries = discoverHostSystemFonts()
	}
	if len(entries) == 0 {
		r.fontsSystemChecked = true
		return nil, nil
	}
	mnt, err := r.Kernel.VFS().MountDisconnected(
		r.Kernel.SupervisorContext(),
		r.RootCreds,
		hostfonts.Name,
		hostfonts.Name,
		&vfs.MountOptions{
			ReadOnly: true,
			GetFilesystemOptions: vfs.GetFilesystemOptions{
				InternalMount: true,
				InternalData:  hostfonts.InternalFilesystemOptions{Entries: entries},
			},
		},
	)
	if err != nil {
		return nil, fmt.Errorf("挂载宿主机系统字体: %w", err)
	}
	r.fontsMount = mnt
	r.fontsSystemChecked = true
	return mnt, nil
}

func (r *Runtime) mountFontsLocked(
	ctx context.Context,
	root vfs.VirtualDentry,
	mkdir0555 func(string) error,
) error {
	r.fontsEverMounted = true
	sysMnt, err := r.ensureSystemFontsMountLocked()
	if err != nil {
		return err
	}
	if err := mkdir0555(mountspec.FontsMountPath); err != nil {
		return err
	}
	if sysMnt != nil {
		if err := mkdir0555(mountspec.FontsSystemMountPath); err != nil {
			return err
		}
		source := vfs.MakeVirtualDentry(sysMnt, sysMnt.Root())
		if err := r.connectReadOnlyDentry(ctx, root, source, mountspec.FontsSystemMountPath); err != nil {
			return fmt.Errorf("连接宿主机系统字体到 %q: %w", mountspec.FontsSystemMountPath, err)
		}
	}
	mountedHostIDs := make([]string, 0, len(r.hostFontImages))
	if len(r.hostFontImages) > 0 {
		if err := mkdir0555(mountspec.FontsHostMountPath); err != nil {
			return err
		}
		for _, img := range r.hostFontImages {
			dest := mountspec.FontsHostMountPath + "/" + img.ID
			if err := mkdir0555(dest); err != nil {
				return err
			}
			imgMnt, err := r.ensureErofsMountLocked(img.ImageName)
			if err != nil {
				return fmt.Errorf("挂载宿主机字体镜像 %q: %w", img.ImageName, err)
			}
			source := vfs.MakeVirtualDentry(imgMnt, imgMnt.Root())
			if err := r.connectReadOnlyDentry(ctx, root, source, dest); err != nil {
				return fmt.Errorf("连接宿主机字体镜像 %q 到 %q: %w", img.ImageName, dest, err)
			}
			mountedHostIDs = append(mountedHostIDs, img.ID)
		}
	}
	conf := renderFontsConf(sysMnt != nil, mountedHostIDs)
	if err := r.writeVFSFile(ctx, root, mountspec.FontsConfigPath, conf, 0o444); err != nil {
		return fmt.Errorf("写入 %q: %w", mountspec.FontsConfigPath, err)
	}
	return nil
}
