package main

import (
	"bufio"
	"net/http"
	"os"
	"os/exec"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/prometheus/common/expfmt"
	"github.com/prometheus/common/model"
)

func TestAndroidMetricServer(t *testing.T) {
	f := newAndroidFixture(t)
	var ids []string
	for range 2 {
		command := f.command(t, []string{"sleep", "120"})
		id := command.Args[len(command.Args)-1]
		f.cleanupContainer(t, id)
		command.Args = slices.Insert(command.Args, len(command.Args)-1, "--detach")
		startCLI(t, command).success(t)
		ids = append(ids, id)
	}
	f.controlOutput(t, "pause", ids[1])
	command := exec.CommandContext(t.Context(), f.binary, "--device", f.bridge.Serial,
		"metric-server", "--listen", "127.0.0.1:0", "--exporter-prefix", "test_")
	stdout, err := command.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	command.Stderr = os.Stderr
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := command.Process.Signal(os.Interrupt); err != nil {
			t.Errorf("stop metric server: %v", err)
		}
		if err := command.Wait(); err != nil {
			t.Errorf("metric server exit: %v", err)
		}
	}()
	url, err := bufio.NewReader(stdout).ReadString('\n')
	if err != nil {
		t.Fatal(err)
	}
	client := &http.Client{Timeout: 35 * time.Second}
	url = strings.TrimSpace(url)
	const metric = "netstack_tcp_current_established"
	read := func(query string) []string {
		t.Helper()
		response, err := client.Get(url + query)
		if err != nil {
			t.Fatal(err)
		}
		defer func() { _ = response.Body.Close() }()
		parser := expfmt.NewTextParser(model.LegacyValidation)
		families, err := parser.TextToMetricFamilies(response.Body)
		if err != nil || response.StatusCode != http.StatusOK {
			t.Fatalf("scrape: status=%s, parse=%v", response.Status, err)
		}
		family := families["test_"+metric]
		if family == nil || (query != "" && len(families) != 1) {
			t.Fatalf("unexpected metric families after prefix and filter: %d", len(families))
		}
		var labels []string
		for _, sample := range family.GetMetric() {
			for _, label := range sample.GetLabel() {
				if label.GetName() == "sandbox" {
					labels = append(labels, label.GetValue())
				}
			}
		}
		slices.Sort(labels)
		return labels
	}
	if got := read(""); !slices.Equal(got, slices.Sorted(slices.Values(ids))) {
		t.Fatalf("running and paused containers: got %v, want %v", got, ids)
	}
	f.controlOutput(t, "kill", ids[0], "KILL")
	f.startWait(t, ids[0], false).result(t, ids[0], 137)
	if got := read("?runsc-sandbox-metrics-filter=^" + metric + "$"); !slices.Equal(got, ids[1:]) {
		t.Fatalf("stopped container was not removed from scrape: %v", got)
	}
}
