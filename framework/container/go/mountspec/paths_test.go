package mountspec

import "testing"

func TestImageNames(t *testing.T) {
	if CoreImageName != "core.erofs" {
		t.Fatalf("CoreImageName = %q, want core.erofs", CoreImageName)
	}
	for name, want := range map[string]string{
		"display":   "features/display.erofs",
		"codec":     "features/codec.erofs",
		"audio":     "features/audio.erofs",
		"inference": "features/inference.erofs",
	} {
		if got := FeatureImageName(name); got != want {
			t.Fatalf("FeatureImageName(%q) = %q, want %q", name, got, want)
		}
	}
	for _, bad := range []string{"", ".", "..", "a/b", `a\b`} {
		func() {
			defer func() {
				if recover() == nil {
					t.Fatalf("FeatureImageName(%q) did not panic", bad)
				}
			}()
			_ = FeatureImageName(bad)
		}()
	}
}
