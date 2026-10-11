package cache

import (
	"context"
	"encoding/xml"
	"errors"
	"fmt"
	"net"
	"os"
	"time"

	"github.com/LukeXeon/rosetta/core/assets"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
)

const (
	ObjectPath    = dbus.ObjectPath("/com/github/rosetta/Sentry/Cache")
	InterfaceName = "com.github.rosetta.Cache"
)

// Server uses upstream's public Handler and ArgumentDecoder APIs. The ordinary
// reply is sent synchronously here so that reply FDs can close after sendmsg.
// It adds no wire framing, acknowledgement method, or godbus modifications.
type Server struct {
	store            *Store
	socket           net.Conn
	introspectionXML string
	feed             *Feed
}

func NewServer(store *Store, socket net.Conn, resources assets.Resources) (*Server, error) {
	if resources == nil {
		return nil, fmt.Errorf("cache: resource reader missing")
	}
	data, err := resources.ReadFile("dbus/cache-introspection.xml")
	if err != nil {
		return nil, fmt.Errorf("cache: introspection resource: %w", err)
	}
	var node struct {
		XMLName xml.Name
		Name    string `xml:"name,attr"`
	}
	if err := xml.Unmarshal(data, &node); err != nil {
		return nil, fmt.Errorf("cache: introspection XML: %w", err)
	}
	if node.XMLName.Local != "node" || node.Name != string(ObjectPath) {
		return nil, fmt.Errorf("cache: introspection object mismatch")
	}
	s := &Server{store: store, socket: socket, introspectionXML: string(data)}
	if store != nil {
		s.feed = store.NewFeed()
	}
	return s, nil
}
func (s *Server) Updates() *Feed { return s.feed }
func (s *Server) Close() {
	if s.feed != nil {
		s.feed.Close()
	}
}
func (s *Server) LookupObject(path dbus.ObjectPath) (dbus.ServerObject, bool) {
	return s, path == ObjectPath
}
func (s *Server) LookupInterface(name string) (dbus.Interface, bool) {
	switch name {
	case InterfaceName:
		return &serverInterface{s, false}, true
	case "org.freedesktop.DBus.Introspectable":
		return &serverInterface{s, true}, true
	default:
		return nil, false
	}
}

type serverInterface struct {
	server        *Server
	introspection bool
}

func (i *serverInterface) LookupMethod(name string) (dbus.Method, bool) {
	if i.introspection {
		return &method{i.server, name}, name == "Introspect"
	}
	switch name {
	case "Ledger", "Load", "Store", "Remove":
		return &method{i.server, name}, true
	default:
		return nil, false
	}
}

type method struct {
	server *Server
	name   string
}

func (m *method) NumArguments() int {
	switch m.name {
	case "Introspect", "Ledger":
		return 0
	case "Store":
		return 2
	default:
		return 1
	}
}
func (m *method) NumReturns() int {
	if m.name == "Load" || m.name == "Ledger" {
		return 3
	}
	return 1
}
func (m *method) ArgumentValue(i int) any {
	switch m.name {
	case "Load":
		return []Query{}
	case "Store":
		if i == 0 {
			return []StorageEntry{}
		}
		return dbus.UnixFD(0)
	case "Remove":
		return []Key{}
	default:
		return nil
	}
}
func (m *method) ReturnValue(i int) any {
	if m.name == "Introspect" {
		return ""
	}
	if m.name == "Ledger" {
		switch i {
		case 0:
			return uint64(0)
		case 1:
			return false
		default:
			return []DirectoryEntry{}
		}
	}
	if m.name != "Load" {
		return []byte{}
	}
	switch i {
	case 0:
		return []Result{}
	case 1:
		return []Entry{}
	default:
		return []dbus.UnixFD{}
	}
}

type request struct {
	connection *dbus.Conn
	socket     net.Conn
	serial     uint32
	sender     string
	reply      bool
	body       []any
	files      map[dbus.UnixFD]*os.File
}

func (r *request) adopt(value any) {
	switch value := value.(type) {
	case dbus.UnixFD:
		if r.files[value] == nil {
			unix.CloseOnExec(int(value))
			r.files[value] = os.NewFile(uintptr(value), "cache-request")
		}
	case []dbus.UnixFD:
		for _, fd := range value {
			r.adopt(fd)
		}
	case []any:
		for _, child := range value {
			r.adopt(child)
		}
	case dbus.Variant:
		r.adopt(value.Value())
	}
}
func (r *request) close() {
	for _, file := range r.files {
		_ = file.Close()
	}
}
func (m *method) DecodeArguments(connection *dbus.Conn, sender string, msg *dbus.Message, body []any) ([]any, error) {
	r := &request{connection: connection, socket: m.server.socket, serial: msg.Serial(), sender: sender,
		reply: msg.Flags&dbus.FlagNoReplyExpected == 0, body: body, files: make(map[dbus.UnixFD]*os.File)}
	for _, arg := range body {
		r.adopt(arg)
	}
	// Only this already-received Message is changed. The caller still receives a
	// standard MethodReply/Error with its original serial, without a second reply.
	msg.Flags |= dbus.FlagNoReplyExpected
	return []any{r}, nil
}
func (r *request) respond(body []any, err error) bool {
	if !r.reply {
		return false
	}
	msg := &dbus.Message{Type: dbus.TypeMethodReply, Headers: map[dbus.HeaderField]dbus.Variant{
		dbus.FieldReplySerial: dbus.MakeVariant(r.serial)}, Body: body}
	if r.sender != "" {
		msg.Headers[dbus.FieldDestination] = dbus.MakeVariant(r.sender)
	}
	if err != nil {
		msg.Type = dbus.TypeError
		msg.Headers[dbus.FieldErrorName] = dbus.MakeVariant("org.freedesktop.DBus.Error.InvalidArgs")
		msg.Body = []any{err.Error()}
		var named *dbus.Error
		if errors.As(err, &named) {
			msg.Headers[dbus.FieldErrorName] = dbus.MakeVariant(named.Name)
			msg.Body = named.Body
		}
	}
	msg.Headers[dbus.FieldSignature] = dbus.MakeVariant(dbus.SignatureOf(msg.Body...))
	if err == nil && len(body) > 0 {
		if _, fullDirectory := body[0].(uint64); fullDirectory {
			if validation := msg.IsValid(); validation != nil {
				r.respond(nil, dbus.NewError("org.freedesktop.DBus.Error.LimitsExceeded", []any{validation.Error()}))
				return false
			}
		}
	}
	ctx, cancel := context.WithTimeout(r.connection.Context(), 5*time.Second)
	defer cancel()
	if r.socket != nil {
		if err := r.socket.SetWriteDeadline(time.Now().Add(5 * time.Second)); err != nil {
			_ = r.connection.Close()
			return false
		}
	}
	// SendWithContext uses upstream's synchronous send path for MethodReply.
	// Its return is used only for FD lifetime, never as proof of remote receipt.
	return r.connection.SendWithContext(ctx, msg, nil).Err == nil
}
func (m *method) Call(args ...any) ([]any, error) {
	r := args[0].(*request)
	defer r.close()
	switch m.name {
	case "Ledger":
		if len(r.body) != 0 {
			r.respond(nil, errors.New("ledger takes no arguments"))
			break
		}
		ledger := Ledger{Revision: 1, Entries: []DirectoryEntry{}}
		if m.server.feed != nil {
			ledger = m.server.feed.Ledger()
		}
		if r.respond([]any{ledger.Revision, ledger.Available, ledger.Entries}, nil) && m.server.feed != nil {
			m.server.feed.Activate(ledger.Revision)
		}
	case "Introspect":
		if len(r.body) != 0 {
			r.respond(nil, errors.New("introspect takes no arguments"))
		} else {
			r.respond([]any{m.server.introspectionXML}, nil)
		}
	case "Load":
		var queries []Query
		err := dbus.Store(r.body, &queries)
		if err != nil {
			r.respond(nil, err)
			break
		}
		if !r.withinLimit(len(queries)) {
			break
		}
		var reply *LoadResult
		if m.server.store == nil {
			reply = &LoadResult{Results: make([]Result, len(queries)), Entries: []Entry{}, Files: []*os.File{}}
			for i := range reply.Results {
				reply.Results[i].Status = statusUnavailable
			}
		} else {
			reply, err = m.server.store.Load(queries)
		}
		if err != nil {
			r.respond(nil, err)
			break
		}
		defer reply.Close()
		fds := make([]dbus.UnixFD, len(reply.Files))
		for i, file := range reply.Files {
			fds[i] = dbus.UnixFD(file.Fd())
		}
		r.respond([]any{reply.Results, reply.Entries, fds}, nil)
	case "Store":
		var entries []StorageEntry
		var fd dbus.UnixFD
		err := dbus.Store(r.body, &entries, &fd)
		if err != nil {
			r.respond(nil, err)
			break
		}
		if !r.withinLimit(len(entries)) {
			break
		}
		var total uint64
		for _, entry := range entries {
			if entry.Length > MaximumBytes || total > MaximumBytes-entry.Length {
				err = dbus.NewError("org.freedesktop.DBus.Error.LimitsExceeded", []any{"cache content exceeds batch limit"})
				break
			}
			total += entry.Length
		}
		if err != nil {
			r.respond(nil, err)
			break
		}
		var statuses []byte
		if m.server.store == nil {
			statuses = make([]byte, len(entries))
			for i := range statuses {
				statuses[i] = statusUnavailable
			}
		} else {
			statuses, err = m.server.store.Store(entries, r.files[fd])
		}
		r.respond([]any{statuses}, err)
	case "Remove":
		var keys []Key
		err := dbus.Store(r.body, &keys)
		if err != nil {
			r.respond(nil, err)
			break
		}
		if !r.withinLimit(len(keys)) {
			break
		}
		var statuses []byte
		if m.server.store == nil {
			statuses = make([]byte, len(keys))
			for i := range statuses {
				statuses[i] = statusUnavailable
			}
		} else {
			statuses, err = m.server.store.Remove(keys)
		}
		r.respond([]any{statuses}, err)
	}
	return nil, nil
}
func (r *request) withinLimit(count int) bool {
	if count <= MaximumEntries {
		return true
	}
	r.respond(nil, dbus.NewError("org.freedesktop.DBus.Error.LimitsExceeded", []any{"cache batch exceeds entry limit"}))
	return false
}
