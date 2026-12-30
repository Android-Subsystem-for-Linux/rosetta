package engine

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/container/go/mountspec"
	specs "github.com/opencontainers/runtime-spec/specs-go"
)

func TestSentrySpecVulkanDriverAnnotation(t *testing.T) {
	dataDir := t.TempDir()
	container := "moby:vk-spec-test"

	validSpecs := []string{
		"system",
		"builtin:a",
		"builtin:turnip",
		"builtin:panvk",
		"builtin:panvk-bifrost",
		"builtin:radv-xclipse",
		"builtin:" + strings.Repeat("a", 64),
		"custom:0123456789abcdef",
		"/data/user/0/foo.so",
	}
	for _, driver := range validSpecs {
		out := mustSentrySpec(t, specs.Spec{
			Version: "1.0.2",
			Annotations: map[string]string{
				mountspec.GraphicsAnnotation:             "true",
				mountspec.GraphicsVulkanDriverAnnotation: driver,
			},
		}, dataDir, container)
		if got := out.Annotations[mountspec.GraphicsVulkanDriverAnnotation]; got != driver {
			t.Fatalf("%s = %q, want %q", mountspec.GraphicsVulkanDriverAnnotation, got, driver)
		}
	}

	invalidSpecs := []string{
		"",
		"unknown:foo",
		"system:extra",
		"builtin:",
		"builtin:-leading-dash",
		"builtin:../foo",
		"builtin:Turnip",
		"builtin:turnip_bad",
		"builtin:" + strings.Repeat("a", 65),
		"custom:",
		"custom:0123456789ABCDEf",
		"custom:0123456789abcde",
		"custom:0123456789abcdef0",
		"relative/vulkan.so",
		"/data/drivers/",
		"/data/../vulkan.so",
		"/data/drivers/.",
		"/data/user/0/foo.so\x00",
	}
	for _, driver := range invalidSpecs {
		raw, err := json.Marshal(specs.Spec{
			Version: "1.0.2",
			Annotations: map[string]string{
				mountspec.GraphicsAnnotation:             "true",
				mountspec.GraphicsVulkanDriverAnnotation: driver,
			},
		})
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err := sentrySpec(raw, dataDir, container); err == nil {
			t.Fatalf("expected error for invalid %s=%q", mountspec.GraphicsVulkanDriverAnnotation, driver)
		}
	}
}
