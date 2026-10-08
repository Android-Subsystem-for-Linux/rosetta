package binfmt

import "testing"

func TestMagicMatchAndInterpreterArguments(t *testing.T) {
	rule, err := ParseRegistration([]byte(":foreign:M:0:\\x7fELF\\x02:\\xff\\xff\\xff\\xff\\xff:/usr/bin/runner:PC\n"))
	if err != nil {
		t.Fatal(err)
	}
	if !rule.PreserveArgv0 || !rule.OpenBinary || !rule.Credentials {
		t.Fatalf("flags = %+v", rule)
	}
	r := NewRegistry()
	if err := r.Register(rule, nil); err != nil {
		t.Fatal(err)
	}
	header := make([]byte, 256)
	copy(header, []byte{0x7f, 'E', 'L', 'F', 2})
	match, err := r.Match(nil, header, "/bin/foreign", []string{"original", "arg"}, nil)
	if err != nil || match == nil {
		t.Fatalf("match = %+v, %v", match, err)
	}
	want := []string{"/usr/bin/runner", "/bin/foreign", "original", "arg"}
	if len(match.Argv) != len(want) {
		t.Fatalf("argv = %#v", match.Argv)
	}
	for i := range want {
		if match.Argv[i] != want[i] {
			t.Fatalf("argv = %#v", match.Argv)
		}
	}
	if !match.OpenBinary || !match.CredentialsFromBinary {
		t.Fatalf("flags = %+v", match)
	}
}

func TestRegistryIsKernelScopedAndNewestRuleWins(t *testing.T) {
	first := NewRegistry()
	second := NewRegistry()
	for _, name := range []string{"older", "newer"} {
		if err := first.Register(Rule{
			Name: name, Kind: Extension, Pattern: []byte("script"), Interpreter: "/" + name,
		}, nil); err != nil {
			t.Fatal(err)
		}
	}
	match, err := first.Match(nil, make([]byte, 256), "/tmp/a.script", []string{"a"}, nil)
	if err != nil || match == nil || match.Interpreter != "/newer" {
		t.Fatalf("first registry: %+v, %v", match, err)
	}
	match, err = second.Match(nil, make([]byte, 256), "/tmp/a.script", []string{"a"}, nil)
	if err != nil || match != nil {
		t.Fatalf("second registry leaked: %+v, %v", match, err)
	}
	first.SetEnabled(false)
	match, err = first.Match(nil, make([]byte, 256), "/tmp/a.script", nil, nil)
	if err != nil || match != nil {
		t.Fatalf("disabled registry: %+v, %v", match, err)
	}
}

func TestSystemRuleSurvivesUserRegistryChanges(t *testing.T) {
	r := NewRegistry()
	system := Rule{Name: "system-x64", Kind: Magic, Pattern: []byte{0x7f, 'E', 'L', 'F'}, Interpreter: "/sys/kernel/x64loader/box64"}
	env := []string{"BOX64_RCFILE=/sys/kernel/x64loader/lib/box64rc"}
	if err := r.SetSystemRule(system, env); err != nil {
		t.Fatal(err)
	}
	env[0] = "BOX64_RCFILE=/tmp/changed"
	user := Rule{Name: "custom-x64", Kind: Magic, Pattern: []byte{0x7f, 'E', 'L', 'F'}, Interpreter: "/usr/bin/custom"}
	if err := r.Register(user, nil); err != nil {
		t.Fatal(err)
	}
	match, err := r.Match(nil, []byte{0x7f, 'E', 'L', 'F'}, "/bin/app", []string{"app"}, nil)
	if err != nil || match == nil || match.Interpreter != user.Interpreter {
		t.Fatalf("用户规则优先级: %+v, %v", match, err)
	}
	r.Clear(nil)
	r.SetEnabled(false)
	match, err = r.Match(nil, []byte{0x7f, 'E', 'L', 'F'}, "/bin/app", []string{"app"}, nil)
	if err != nil || match == nil || match.Interpreter != system.Interpreter ||
		len(match.EnvAdd) != 1 || match.EnvAdd[0] != "BOX64_RCFILE=/sys/kernel/x64loader/lib/box64rc" {
		t.Fatalf("系统规则恢复: %+v, %v", match, err)
	}
	_, listed := r.Status()
	if len(listed) != 0 {
		t.Fatalf("系统规则泄露到 binfmt_misc 管理文件: %+v", listed)
	}
}

func TestCommands(t *testing.T) {
	for _, tc := range []struct {
		input string
		want  int
	}{
		{"", 0}, {"0\n", 1}, {"1", 2}, {"-1\n", 3},
	} {
		got, err := ParseCommand([]byte(tc.input))
		if err != nil || got != tc.want {
			t.Fatalf("ParseCommand(%q) = %d, %v", tc.input, got, err)
		}
	}
	if _, err := ParseCommand([]byte("2")); err == nil {
		t.Fatal("accepted invalid command")
	}
}
