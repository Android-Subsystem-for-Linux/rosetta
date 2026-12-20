package engine

import (
	"testing"

	"github.com/containerd/containerd/v2/core/mount"
)

func TestDiffUpperDir(t *testing.T) {
	cases := []struct {
		name      string
		lower     []mount.Mount
		upper     []mount.Mount
		wantDir   string
		wantEmpty bool
		wantErr   bool
	}{
		{
			name:    "first layer from scratch",
			lower:   nil,
			upper:   []mount.Mount{{Type: "bind", Source: "/layers/1"}},
			wantDir: "/layers/1",
		},
		{
			name:    "active overlay over single lower",
			lower:   []mount.Mount{{Type: "bind", Source: "/layers/1", Options: []string{"ro", "rbind"}}},
			upper:   []mount.Mount{{Type: "overlay", Options: []string{"workdir=/w", "upperdir=/layers/2", "lowerdir=/layers/1"}}},
			wantDir: "/layers/2",
		},
		{
			name:    "active overlay over multi lower",
			lower:   []mount.Mount{{Type: "overlay", Options: []string{"lowerdir=/layers/2:/layers/1"}}},
			upper:   []mount.Mount{{Type: "overlay", Options: []string{"workdir=/w", "upperdir=/layers/3", "lowerdir=/layers/2:/layers/1"}}},
			wantDir: "/layers/3",
		},
		{
			name:    "committed view overlay over parent view",
			lower:   []mount.Mount{{Type: "overlay", Options: []string{"lowerdir=/layers/2:/layers/1"}}},
			upper:   []mount.Mount{{Type: "overlay", Options: []string{"lowerdir=/layers/3:/layers/2:/layers/1"}}},
			wantDir: "/layers/3",
		},
		{
			name:      "identical stacks produce empty diff",
			lower:     []mount.Mount{{Type: "bind", Source: "/layers/1"}},
			upper:     []mount.Mount{{Type: "bind", Source: "/layers/1"}},
			wantEmpty: true,
		},
		{
			name:    "non-adjacent stacks rejected",
			lower:   []mount.Mount{{Type: "bind", Source: "/layers/1"}},
			upper:   []mount.Mount{{Type: "overlay", Options: []string{"upperdir=/layers/3", "lowerdir=/layers/2:/layers/1"}}},
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			dir, empty, err := diffUpperDir(tc.lower, tc.upper)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got dir=%q empty=%v", dir, empty)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			if dir != tc.wantDir || empty != tc.wantEmpty {
				t.Fatalf("got (%q, %v), want (%q, %v)", dir, empty, tc.wantDir, tc.wantEmpty)
			}
		})
	}
}
