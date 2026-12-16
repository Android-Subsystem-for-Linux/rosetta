package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"regexp"
	"strings"
	"unicode/utf8"
)

// targetPolicy is how one syscall test executes. Targets without an upstream declaration only
// carry the budget and isolation the run gives them.
type targetPolicy struct {
	Label           string `json:"label,omitempty"`
	Declaration     string `json:"declaration,omitempty"`
	Size            string `json:"size,omitempty"`
	Timeout         string `json:"timeout,omitempty"`
	TimeoutExplicit bool   `json:"timeout_explicit"`
	TimeoutSeconds  int    `json:"timeout_seconds"`
	ShardCount      int    `json:"shard_count"`
	OneSandbox      bool   `json:"one_sandbox"`
	BudgetSource    string `json:"budget_source"`
}

func (p targetPolicy) MarshalJSON() ([]byte, error) {
	type declared targetPolicy
	if p.BudgetSource == "upstream" {
		return json.Marshal(declared(p))
	}
	budget := map[string]any{"budget_source": p.BudgetSource, "timeout_seconds": p.TimeoutSeconds,
		"shard_count": p.ShardCount, "one_sandbox": p.OneSandbox}
	switch p.BudgetSource {
	case "supplemental-explicit":
		// The frozen report distinguishes a binary without a declaration from a standalone probe.
		for _, name := range []string{"label", "declaration", "size", "timeout"} {
			budget[name] = nil
		}
	case "standalone-probe":
	default:
		return nil, fmt.Errorf("unknown budget source %q", p.BudgetSource)
	}
	return json.Marshal(budget)
}

// policyFreeze is the execution policy emitted by //tests/upstream:policy_json and checked
// across baseline comparisons.
type policyFreeze struct {
	Release          string                  `json:"release"`
	Commit           string                  `json:"commit"`
	BazelVersion     string                  `json:"bazel_version"`
	TimeoutSeconds   map[string]int          `json:"timeout_seconds"`
	TimeoutReference string                  `json:"timeout_reference"`
	SourceSHA256     map[string]string       `json:"source_sha256"`
	BinaryTargets    []string                `json:"binary_targets"`
	Targets          map[string]targetPolicy `json:"targets"`
}

// upstreamPolicy wraps the Bazel-evaluated upstream policy manifest.
type upstreamPolicy struct {
	frozen   policyFreeze
	binaries []string
	targets  map[string]targetPolicy
}

func loadUpstreamPolicyFile(path string) (*upstreamPolicy, error) {
	var frozen policyFreeze
	if err := readJSON(path, &frozen); err != nil {
		return nil, fmt.Errorf("read upstream policy %s: %w", path, err)
	}
	if frozen.Release == "" || frozen.Commit == "" || len(frozen.BinaryTargets) == 0 ||
		len(frozen.Targets) == 0 || len(frozen.SourceSHA256) == 0 {
		return nil, fmt.Errorf("upstream policy %s is incomplete", path)
	}
	return &upstreamPolicy{
		frozen:   frozen,
		binaries: frozen.BinaryTargets,
		targets:  frozen.Targets,
	}, nil
}

func (t *tool) loadUpstreamPolicy() (*upstreamPolicy, error) {
	policyPath, err := t.bazelBuildSingle("", "//tests/upstream:policy_json")
	if err != nil {
		return nil, err
	}
	return loadUpstreamPolicyFile(policyPath)
}

func (p *upstreamPolicy) freeze() policyFreeze {
	return p.frozen
}

var caseParts = regexp.MustCompile(`[./]`)

// enabled reports whether GTest runs the case: DISABLED_ suites and tests keep their index.
func enabled(name string) bool {
	for _, part := range caseParts.Split(name, -1) {
		if strings.HasPrefix(part, "DISABLED_") {
			return false
		}
	}
	return true
}

// matches applies a --gtest_filter expression: positive patterns, then '-' and negative ones.
func matches(name, filter string) bool {
	if filter == "" {
		return true
	}
	positive, negative, _ := strings.Cut(filter, "-")
	if positive == "" {
		positive = "*"
	}
	match := func(patterns string) bool {
		for _, pattern := range strings.Split(patterns, ":") {
			expression := strings.NewReplacer(`\*`, ".*", `\?`, ".").Replace(regexp.QuoteMeta(pattern))
			if pattern != "" && regexp.MustCompile("^"+expression+"$").MatchString(name) {
				return true
			}
		}
		return false
	}
	return match(positive) && !match(negative)
}

// planShards assigns the discovery indices round-robin, like upstream TestIndicesForShard;
// disabled cases still take an index.
func planShards(target string, policy targetPolicy, cases []string, filter string) upstreamPlan {
	plan := upstreamPlan{Target: target, Policy: policy, Discovered: cases, DiscoverySHA256: pythonListDigest(cases)}
	if filter != "" {
		plan.GTestFilter = &filter
	}
	for index := range policy.ShardCount {
		shard := plannedShard{Index: index, Selected: []string{}, Cases: []string{}}
		for position := index; position < len(cases); position += policy.ShardCount {
			name := cases[position]
			shard.Selected = append(shard.Selected, name)
			if enabled(name) && matches(name, filter) {
				shard.Cases = append(shard.Cases, name)
			}
		}
		plan.Shards = append(plan.Shards, shard)
	}
	return plan
}

// pythonListDigest is the SHA-256 of json.dumps(cases) in Python, which earlier runs recorded.
func pythonListDigest(cases []string) string {
	var text bytes.Buffer
	text.WriteByte('[')
	for i, name := range cases {
		if i > 0 {
			text.WriteString(", ")
		}
		text.WriteByte('"')
		for _, r := range name {
			switch {
			case r == '"' || r == '\\':
				text.WriteByte('\\')
				text.WriteRune(r)
			case r < 0x20 || r >= utf8.RuneSelf:
				for _, unit := range utf16Units(r) {
					fmt.Fprintf(&text, `\u%04x`, unit)
				}
			default:
				text.WriteRune(r)
			}
		}
		text.WriteByte('"')
	}
	text.WriteByte(']')
	sum := sha256.Sum256(text.Bytes())
	return hex.EncodeToString(sum[:])
}

func utf16Units(r rune) []rune {
	if r < 0x10000 {
		return []rune{r}
	}
	r -= 0x10000
	return []rune{0xd800 + r>>10, 0xdc00 + r&0x3ff}
}
