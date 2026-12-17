package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/tools/device/adb"
)

// device is one temporary working directory on an Android device.
type device struct {
	adb.Client
	dir string
}

func (t *tool) newDevice() *device {
	return &device{Client: adb.Client{Serial: t.serial, Bin: adb.ResolveBin(t.root)}}
}

func (t *tool) open() (*device, error) {
	d := t.newDevice()
	dir, err := d.Shell("mktemp", "-d", "/data/local/tmp/rosetta-"+t.name+".XXXXXX")
	if err != nil {
		return nil, err
	}
	d.dir = dir
	if !strings.HasPrefix(d.dir, "/data/local/tmp/rosetta-") {
		return nil, fmt.Errorf("mktemp on the device returned %q", d.dir)
	}
	// The app copies its inputs from here with run-as; mktemp creates the directory 0700.
	if _, err := d.Shell("chmod", "755", d.dir); err != nil {
		d.close()
		return nil, err
	}
	if properties, err := d.Shell("getprop"); err == nil {
		_ = os.WriteFile(filepath.Join(t.report, "device-properties.txt"), []byte(properties+"\n"), 0o644)
	}
	return d, nil
}

func (d *device) close() {
	_, _ = d.Shell("rm", "-rf", d.dir)
}

func (d *device) runAs(argv ...string) (string, error) {
	return d.RunAs(appPackage, argv...)
}

func (d *device) startMainActivity() error {
	return d.StartActivity(appPackage, appPackage+".MainActivity")
}

// path names a file inside the device working directory.
func (d *device) path(name string) string { return d.dir + "/" + name }

// push copies a host file into the working directory and makes it executable.
func (d *device) push(local, name string) error {
	if _, err := d.Output("push", local, d.path(name)); err != nil {
		return err
	}
	_, err := d.Shell("chmod", "755", d.path(name))
	return err
}

func (d *device) pull(name, local string) error {
	_, err := d.Output("pull", d.path(name), local)
	return err
}
