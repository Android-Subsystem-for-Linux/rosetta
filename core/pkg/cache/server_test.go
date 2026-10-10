//go:build !rosetta_mobile_assets

package cache

import (
	"encoding/xml"
	"testing"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/godbus/dbus/v5"
)

func TestIntrospectionResourceMatchesServer(t *testing.T) {
	server, err := NewServer(nil, nil, assets.New())
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(server.Close)
	cacheInterface, _ := server.LookupInterface(InterfaceName)
	for _, name := range []string{"Fetch", "Publish", "Pull", "Push", "CacheUpdated", "CachesUpdated", "FilesUpdated"} {
		if _, ok := cacheInterface.LookupMethod(name); ok {
			t.Fatalf("unexpected cache method: %s", name)
		}
	}
	var node struct {
		Interfaces []struct {
			Name    string `xml:"name,attr"`
			Methods []struct {
				Name string `xml:"name,attr"`
				Args []struct {
					Type      string `xml:"type,attr"`
					Direction string `xml:"direction,attr"`
				} `xml:"arg"`
			} `xml:"method"`
		} `xml:"interface"`
	}
	if err := xml.Unmarshal([]byte(server.introspectionXML), &node); err != nil {
		t.Fatal(err)
	}
	for _, iface := range node.Interfaces {
		// Peer is implemented by the upstream D-Bus connection itself.
		if iface.Name == "org.freedesktop.DBus.Peer" {
			continue
		}
		implementation, ok := server.LookupInterface(iface.Name)
		if !ok {
			t.Fatalf("undeclared server interface: %s", iface.Name)
		}
		for _, entry := range iface.Methods {
			method, ok := implementation.LookupMethod(entry.Name)
			if !ok {
				t.Fatalf("undeclared server method: %s", entry.Name)
			}
			var inputs, outputs string
			for _, arg := range entry.Args {
				if arg.Direction == "in" {
					inputs += arg.Type
				} else {
					outputs += arg.Type
				}
			}
			inputValues := make([]any, method.NumArguments())
			for i := range inputValues {
				inputValues[i] = method.ArgumentValue(i)
			}
			outputValues := make([]any, method.NumReturns())
			for i := range outputValues {
				outputValues[i] = method.ReturnValue(i)
			}
			if actual := dbus.SignatureOf(inputValues...).String(); actual != inputs {
				t.Fatalf("%s input signature: XML=%s server=%s", entry.Name, inputs, actual)
			}
			if actual := dbus.SignatureOf(outputValues...).String(); actual != outputs {
				t.Fatalf("%s output signature: XML=%s server=%s", entry.Name, outputs, actual)
			}
		}
	}
}
