// Package binfmt implements a kernel-scoped binfmt_misc registry outside gVisor.
package binfmt

import (
	"fmt"
	"strings"
	"sync"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/loader"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

type Kind uint8

const (
	Extension Kind = iota
	Magic
)

// Rule is immutable once registered. Fixed interpreter files are supplied
// separately so the registry can own one reference for each rule.
//
// +stateify savable
type Rule struct {
	Name             string
	Kind             Kind
	Offset           int
	Pattern          []byte
	Mask             []byte
	Interpreter      string
	PreserveArgv0    bool
	OpenBinary       bool
	Credentials      bool
	FixedInterpreter bool
}

// +stateify savable
type entry struct {
	id      uint64
	rule    Rule
	enabled bool
	file    *vfs.FileDescription
	envAdd  []string
}

// Registry belongs to one gVisor Kernel. A second Kernel gets a separate
// registration list even when both run in the same Go process.
//
// +stateify savable
type Registry struct {
	mu      sync.RWMutex `state:"nosave"`
	enabled bool
	entries []*entry // newest first, matching Linux's registration order
	system  []*entry // kernel-owned fallback rules, independent of binfmt_misc state
	nextID  uint64
}

var _ loader.BinaryFormatHandler = (*Registry)(nil)

func NewRegistry() *Registry { return &Registry{enabled: true} }

func validRule(rule Rule, fixedFile *vfs.FileDescription) bool {
	return !(rule.Name == "" || rule.Name == "." || rule.Name == ".." || strings.ContainsAny(rule.Name, "/\x00") ||
		rule.Interpreter == "" || len(rule.Pattern) == 0 ||
		(rule.Kind != Extension && rule.Kind != Magic) ||
		(rule.Kind == Magic && (rule.Offset < 0 || len(rule.Pattern) > 256 || rule.Offset > 256-len(rule.Pattern))) ||
		(rule.Kind == Extension && strings.ContainsAny(string(rule.Pattern), "/\x00")) ||
		(rule.Kind == Magic && rule.Mask != nil && len(rule.Mask) != len(rule.Pattern)) ||
		(rule.FixedInterpreter != (fixedFile != nil)) ||
		(rule.Credentials && !rule.OpenBinary))
}

func cloneRule(rule Rule) Rule {
	clone := rule
	clone.Pattern = append([]byte(nil), rule.Pattern...)
	clone.Mask = append([]byte(nil), rule.Mask...)
	return clone
}

func (r *Registry) Register(rule Rule, fixedFile *vfs.FileDescription) error {
	if !validRule(rule, fixedFile) {
		return linuxerr.EINVAL
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, current := range r.entries {
		if current.rule.Name == rule.Name {
			return linuxerr.EEXIST
		}
	}
	if fixedFile != nil {
		fixedFile.IncRef()
	}
	r.nextID++
	r.entries = append([]*entry{{id: r.nextID, rule: cloneRule(rule), enabled: true, file: fixedFile}}, r.entries...)
	return nil
}

// SetSystemRule 安装独立于 binfmt_misc 用户管理状态的后备规则。
// 用户规则仍先匹配；系统规则既不会出现在管理文件系统中，也不会被 Clear 删除。
func (r *Registry) SetSystemRule(rule Rule, envAdd []string) error {
	if !validRule(rule, nil) {
		return linuxerr.EINVAL
	}
	for _, variable := range envAdd {
		separator := strings.IndexByte(variable, '=')
		if separator <= 0 || strings.IndexByte(variable, 0) >= 0 {
			return linuxerr.EINVAL
		}
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, current := range r.system {
		if current.rule.Name == rule.Name {
			return linuxerr.EEXIST
		}
	}
	r.system = append(r.system, &entry{
		rule: cloneRule(rule), enabled: true, envAdd: append([]string(nil), envAdd...),
	})
	return nil
}

func (r *Registry) SetEnabled(enabled bool) {
	r.mu.Lock()
	r.enabled = enabled
	r.mu.Unlock()
}

func (r *Registry) Clear(ctx context.Context) {
	r.mu.Lock()
	old := r.entries
	r.entries = nil
	r.mu.Unlock()
	for _, e := range old {
		if e.file != nil {
			e.file.DecRef(ctx)
		}
	}
}

func (r *Registry) Match(_ context.Context, header []byte, filename string, argv []string, _ *vfs.FileDescription) (*loader.BinaryFormatMatch, error) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	if r.enabled {
		for _, e := range r.entries {
			if e.enabled && e.matches(header, filename) {
				return e.rewrite(filename, argv), nil
			}
		}
	}
	for _, e := range r.system {
		if e.matches(header, filename) {
			return e.rewrite(filename, argv), nil
		}
	}
	return nil, nil
}

func (e *entry) rewrite(filename string, argv []string) *loader.BinaryFormatMatch {
	rule := &e.rule
	out := &loader.BinaryFormatMatch{
		Interpreter:           rule.Interpreter,
		OpenBinary:            rule.OpenBinary,
		CredentialsFromBinary: rule.Credentials,
		EnvAdd:                append([]string(nil), e.envAdd...),
	}
	if rule.PreserveArgv0 {
		out.Argv = append([]string{rule.Interpreter, filename}, argv...)
	} else if len(argv) > 0 {
		out.Argv = append([]string{rule.Interpreter, filename}, argv[1:]...)
	} else {
		out.Argv = []string{rule.Interpreter, filename}
	}
	if e.file != nil {
		e.file.IncRef()
		out.InterpreterFile = e.file
	}
	return out
}

func (e *entry) matches(header []byte, filename string) bool {
	rule := &e.rule
	if rule.Kind == Extension {
		i := strings.LastIndexByte(filename, '.')
		return i >= 0 && filename[i+1:] == string(rule.Pattern)
	}
	if rule.Offset < 0 || rule.Offset+len(rule.Pattern) > len(header) {
		return false
	}
	for i, b := range rule.Pattern {
		mask := byte(0xff)
		if rule.Mask != nil {
			mask = rule.Mask[i]
		}
		if (header[rule.Offset+i]^b)&mask != 0 {
			return false
		}
	}
	return true
}

type RuleStatus struct {
	ID      uint64
	Rule    Rule
	Enabled bool
}

func (r *Registry) Status() (bool, []RuleStatus) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	out := make([]RuleStatus, len(r.entries))
	for i, e := range r.entries {
		out[i] = e.status()
	}
	return r.enabled, out
}

func (r *Registry) Lookup(name string) (RuleStatus, bool) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	for _, e := range r.entries {
		if e.rule.Name == name {
			return e.status(), true
		}
	}
	return RuleStatus{}, false
}

func (r *Registry) LookupID(id uint64) (RuleStatus, bool) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	for _, e := range r.entries {
		if e.id == id {
			return e.status(), true
		}
	}
	return RuleStatus{}, false
}

func (e *entry) status() RuleStatus {
	clone := e.rule
	clone.Pattern = append([]byte(nil), clone.Pattern...)
	clone.Mask = append([]byte(nil), clone.Mask...)
	return RuleStatus{ID: e.id, Rule: clone, Enabled: e.enabled}
}

func (r *Registry) SetRuleEnabledID(id uint64, enabled bool) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, e := range r.entries {
		if e.id == id {
			e.enabled = enabled
			return nil
		}
	}
	return linuxerr.ENOENT
}

func (r *Registry) RemoveID(ctx context.Context, id uint64) error {
	r.mu.Lock()
	for i, e := range r.entries {
		if e.id == id {
			r.entries = append(r.entries[:i], r.entries[i+1:]...)
			r.mu.Unlock()
			if e.file != nil {
				e.file.DecRef(ctx)
			}
			return nil
		}
	}
	r.mu.Unlock()
	return linuxerr.ENOENT
}

func (s RuleStatus) String() string {
	var b strings.Builder
	if s.Enabled {
		b.WriteString("enabled\n")
	} else {
		b.WriteString("disabled\n")
	}
	fmt.Fprintf(&b, "interpreter %s\nflags: ", s.Rule.Interpreter)
	if s.Rule.PreserveArgv0 {
		b.WriteByte('P')
	}
	if s.Rule.OpenBinary {
		b.WriteByte('O')
	}
	if s.Rule.Credentials {
		b.WriteByte('C')
	}
	if s.Rule.FixedInterpreter {
		b.WriteByte('F')
	}
	b.WriteByte('\n')
	if s.Rule.Kind == Extension {
		fmt.Fprintf(&b, "extension .%s\n", s.Rule.Pattern)
	} else {
		fmt.Fprintf(&b, "offset %d\nmagic %x\n", s.Rule.Offset, s.Rule.Pattern)
		if s.Rule.Mask != nil {
			fmt.Fprintf(&b, "mask %x\n", s.Rule.Mask)
		}
	}
	return b.String()
}
