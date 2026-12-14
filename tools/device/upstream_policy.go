package main

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"encoding/xml"
	"fmt"
	"os"
	"os/exec"
	"regexp"
	"sort"
	"strings"
	"unicode/utf8"

	"go.starlark.net/syntax"
)

// The gVisor release whose original syscall tests and execution policy the baseline uses; it
// is the release 3rdparty/gvisor is based on.
const (
	upstreamRelease = "release-20261207.0"
	upstreamCommit  = "78acc7acc9a0a988c2326cef75bda80f69c59723"
	upstreamBazel   = "9.3.3"
)

var (
	// Bazel's default test timeouts, https://bazel.build/reference/test-encyclopedia.
	bazelTimeouts = map[string]int{"short": 60, "moderate": 300, "long": 900, "eternal": 3600}
	sizeTimeouts  = map[string]string{"small": "short", "medium": "moderate", "large": "long", "enormous": "eternal"}
	policySources = []string{"test/syscalls/BUILD", "test/syscalls/linux/BUILD", ".bazelrc",
		"test/runner/defs.bzl", "test/runner/main.go",
		"test/runner/gtest/gtest.go", "tools/defs.bzl", "tools/bazeldefs/defs.bzl",
		"tools/bazeldefs/platforms.bzl", "pkg/test/testutil/testutil.go",
		"images/default/bazelversion"}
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

// policyFreeze is the execution policy a run records and the comparison checks.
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

// upstreamPolicy resolves the policy from the unmodified BUILD files of the fixed release.
type upstreamPolicy struct {
	source   map[string][]byte
	binaries []string
	targets  map[string]targetPolicy
}

func loadUpstreamPolicy(gvisor string) (*upstreamPolicy, error) {
	p := &upstreamPolicy{source: map[string][]byte{}, targets: map[string]targetPolicy{}}
	for _, name := range policySources {
		out, err := exec.Command("git", "-C", gvisor, "show", upstreamCommit+":"+name).Output()
		if err != nil {
			return nil, fmt.Errorf("git show %s:%s: %w", upstreamCommit, name, err)
		}
		p.source[name] = out
	}
	if version := strings.TrimSpace(string(p.source["images/default/bazelversion"])); version != upstreamBazel {
		return nil, fmt.Errorf("upstream Bazel version is %s, expected %s", version, upstreamBazel)
	}
	binaries, err := p.parse("test/syscalls/linux/BUILD")
	if err != nil {
		return nil, err
	}
	for _, statement := range binaries.Stmts {
		if call, name := starlarkCall(statement); name == "cc_binary" {
			if binary, _ := keywords(call)["name"].(*syntax.Literal); binary != nil &&
				strings.HasSuffix(binary.Value.(string), "_test") {
				p.binaries = append(p.binaries, binary.Value.(string))
			}
		}
	}
	sort.Strings(p.binaries)
	return p, p.resolveTargets()
}

func (p *upstreamPolicy) parse(name string) (*syntax.File, error) {
	options := &syntax.FileOptions{Set: true, While: true, TopLevelControl: true, GlobalReassign: true}
	return options.Parse(name, p.source[name], 0)
}

// resolveTargets applies the syscall_test macro defaults to every declaration, the way Bazel
// evaluates test/syscalls/BUILD.
func (p *upstreamPolicy) resolveTargets() error {
	constants := map[string]any{}
	tools, err := p.parse("tools/bazeldefs/defs.bzl")
	if err != nil {
		return err
	}
	for _, statement := range tools.Stmts {
		if assign, ok := statement.(*syntax.AssignStmt); ok {
			if name, ok := assign.LHS.(*syntax.Ident); ok && (name.Name == "more_shards" || name.Name == "most_shards") {
				if constants[name.Name], err = starlarkValue(assign.RHS, nil); err != nil {
					return err
				}
			}
		}
	}
	macros, err := p.parse("test/runner/defs.bzl")
	if err != nil {
		return err
	}
	defaults := map[string]map[string]syntax.Expr{}
	for _, statement := range macros.Stmts {
		if def, ok := statement.(*syntax.DefStmt); ok {
			parameters := map[string]syntax.Expr{}
			for _, parameter := range def.Params {
				if binary, ok := parameter.(*syntax.BinaryExpr); ok && binary.Op == syntax.EQ {
					parameters[binary.X.(*syntax.Ident).Name] = binary.Y
				}
			}
			defaults[def.Name.Name] = parameters
		}
	}
	build, err := p.parse("test/syscalls/BUILD")
	if err != nil {
		return err
	}
	for _, statement := range build.Stmts {
		if _, ok := statement.(*syntax.LoadStmt); ok {
			continue
		}
		call, name := starlarkCall(statement)
		switch {
		case name == "package" || name == "test_suite":
			continue
		case name != "syscall_test":
			return fmt.Errorf("test/syscalls/BUILD:%d: unsupported statement", statementLine(statement))
		}
		if err := p.resolveTarget(call, constants, defaults); err != nil {
			return fmt.Errorf("test/syscalls/BUILD:%d: %w", statementLine(statement), err)
		}
	}
	return nil
}

func (p *upstreamPolicy) resolveTarget(call *syntax.CallExpr, constants map[string]any, defaults map[string]map[string]syntax.Expr) error {
	given := keywords(call)
	if len(given) != len(call.Args) {
		return fmt.Errorf("syscall_test with positional arguments")
	}
	value := func(name, macro string) (any, error) {
		if expression, ok := given[name]; ok {
			return starlarkValue(expression, constants)
		}
		return starlarkValue(defaults[macro][name], constants)
	}
	values := map[string]any{}
	for name, macro := range map[string]string{"test": "", "size": "syscall_test", "timeout": "syscall_test_variants",
		"one_sandbox": "syscall_test", "add_directfs": "syscall_test", "overlay": "syscall_test", "nftables": "syscall_test"} {
		var err error
		if values[name], err = value(name, macro); err != nil {
			return fmt.Errorf("%s: %w", name, err)
		}
	}
	shards := 1
	if expression, ok := given["shard_count"]; ok {
		count, err := starlarkValue(expression, constants)
		if shards, ok = count.(int); err != nil || !ok || shards < 1 {
			return fmt.Errorf("shard_count %v: %v", count, err)
		}
	}
	size := values["size"].(string)
	timeout, explicit := values["timeout"].(string)
	if !explicit {
		timeout = sizeTimeouts[size]
	}
	variant := "_runsc_systrap"
	for _, option := range []struct{ name, suffix string }{{"overlay", "_overlay"}, {"add_directfs", "_directfs"}, {"nftables", "_nftables"}} {
		if values[option.name] == true {
			variant += option.suffix
		}
	}
	_, target, _ := strings.Cut(values["test"].(string), ":")
	p.targets[target] = targetPolicy{
		Label:           "//test/syscalls:" + target + variant,
		Declaration:     fmt.Sprintf("test/syscalls/BUILD:%d", call.Fn.(*syntax.Ident).NamePos.Line),
		Size:            size,
		Timeout:         timeout,
		TimeoutExplicit: explicit,
		TimeoutSeconds:  bazelTimeouts[timeout],
		ShardCount:      shards,
		OneSandbox:      values["one_sandbox"].(bool),
		BudgetSource:    "upstream",
	}
	return nil
}

func starlarkCall(statement syntax.Stmt) (*syntax.CallExpr, string) {
	if expression, ok := statement.(*syntax.ExprStmt); ok {
		if call, ok := expression.X.(*syntax.CallExpr); ok {
			if name, ok := call.Fn.(*syntax.Ident); ok {
				return call, name.Name
			}
		}
	}
	return nil, ""
}

func statementLine(statement syntax.Stmt) int32 {
	start, _ := statement.Span()
	return start.Line
}

func keywords(call *syntax.CallExpr) map[string]syntax.Expr {
	named := map[string]syntax.Expr{}
	for _, argument := range call.Args {
		if binary, ok := argument.(*syntax.BinaryExpr); ok && binary.Op == syntax.EQ {
			named[binary.X.(*syntax.Ident).Name] = binary.Y
		}
	}
	return named
}

// starlarkValue evaluates the literals and named constants the declarations use.
func starlarkValue(expression syntax.Expr, constants map[string]any) (any, error) {
	switch e := expression.(type) {
	case *syntax.Literal:
		if number, ok := e.Value.(int64); ok {
			return int(number), nil
		}
		return e.Value, nil
	case *syntax.Ident:
		switch e.Name {
		case "True":
			return true, nil
		case "False":
			return false, nil
		case "None":
			return nil, nil
		}
		if value, ok := constants[e.Name]; ok {
			return value, nil
		}
	}
	start, _ := expression.Span()
	return nil, fmt.Errorf("%s: not a literal or known constant", start)
}

func (p *upstreamPolicy) freeze() policyFreeze {
	sources := map[string]string{}
	for name, text := range p.source {
		sum := sha256.Sum256(text)
		sources[name] = hex.EncodeToString(sum[:])
	}
	return policyFreeze{
		Release: upstreamRelease, Commit: upstreamCommit, BazelVersion: upstreamBazel,
		TimeoutSeconds: bazelTimeouts, TimeoutReference: "https://bazel.build/reference/test-encyclopedia",
		SourceSHA256: sources, BinaryTargets: p.binaries, Targets: p.targets,
	}
}

// verifyBazel checks the resolved policy against Bazel's own evaluation of the rules and the
// binary inventory it built.
func (p *upstreamPolicy) verifyBazel(rules, inventory string) error {
	listed, err := os.ReadFile(inventory)
	if err != nil {
		return err
	}
	var names []string
	for _, name := range strings.Fields(string(listed)) {
		if strings.HasSuffix(name, "_test") {
			names = append(names, name)
		}
	}
	sort.Strings(names)
	if strings.Join(names, " ") != strings.Join(p.binaries, " ") {
		return fmt.Errorf("Bazel built %d syscall binaries, the release declares %d", len(names), len(p.binaries))
	}
	data, err := os.ReadFile(rules)
	if err != nil {
		return err
	}
	var query struct {
		Rules []struct {
			Name    string `xml:"name,attr"`
			Entries []struct {
				Name  string `xml:"name,attr"`
				Value string `xml:"value,attr"`
				Items []struct {
					Value string `xml:"value,attr"`
				} `xml:",any"`
			} `xml:",any"`
		} `xml:"rule"`
	}
	// encoding/xml only reads XML 1.0; Bazel declares 1.1 but writes nothing 1.0 lacks.
	data = bytes.Replace(data, []byte(`<?xml version="1.1"`), []byte(`<?xml version="1.0"`), 1)
	if err := xml.Unmarshal(data, &query); err != nil {
		return err
	}
	attributes := map[string]map[string]string{}
	for _, rule := range query.Rules {
		values := map[string]string{}
		for _, entry := range rule.Entries {
			values[entry.Name] = entry.Value
			for _, item := range entry.Items {
				values[entry.Name+"\x00"+item.Value] = "listed"
			}
		}
		attributes[rule.Name] = values
	}
	for target, policy := range p.targets {
		rule := attributes[policy.Label]
		if rule == nil {
			return fmt.Errorf("%s: Bazel has no rule %s", target, policy.Label)
		}
		shards := 0
		fmt.Sscan(rule["shard_count"], &shards)
		if rule["size"] != policy.Size || rule["timeout"] != policy.Timeout || max(1, shards) != policy.ShardCount {
			return fmt.Errorf("%s: Bazel size=%s timeout=%s shard_count=%s, resolved %s %s %d", target,
				rule["size"], rule["timeout"], rule["shard_count"], policy.Size, policy.Timeout, policy.ShardCount)
		}
		sandbox := "--one-sandbox=False"
		if policy.OneSandbox {
			sandbox = "--one-sandbox=True"
		}
		if rule["runner_args\x00"+sandbox] == "" {
			return fmt.Errorf("%s: Bazel runner_args lack %s", target, sandbox)
		}
	}
	return nil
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
