package main

import (
	"fmt"
	"os"
	"path/filepath"
	"regexp"
)

func runInstrumentation(t *tool, arguments []string) error {
	set := t.flags("CLASS[#METHOD]")
	if err := t.parse(set, arguments); err != nil {
		return err
	}
	if set.NArg() != 1 || t.serial == "" {
		return fmt.Errorf("instrument requires a device serial and one JUnit class or method")
	}
	d := device{serial: t.serial}
	log := filepath.Join(t.report, "instrumentation.log")
	code, err := d.runLogged([]string{"am", "instrument", "-w", "-e", "class", set.Arg(0), testPackage + "/androidx.test.runner.AndroidJUnitRunner"}, log)
	if err != nil {
		return err
	}
	if code != 0 {
		return fmt.Errorf("instrumentation exited with status %d, see %s", code, log)
	}
	return verifyJUnitOK(log)
}

var junitOKPattern = regexp.MustCompile(`(?m)^OK \([1-9][0-9]* tests?\)\s*$`)

func verifyJUnitOK(logPath string) error {
	result, err := os.ReadFile(logPath)
	if err != nil {
		return err
	}
	if !junitOKPattern.Match(result) {
		return fmt.Errorf("JUnit did not report a passing test, see %s", logPath)
	}
	return nil
}
