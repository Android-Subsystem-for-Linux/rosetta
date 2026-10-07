package cache

import (
	"context"
	"errors"
	"net"
	"os"
	"time"

	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
)

const (
	ObjectPath       = dbus.ObjectPath("/com/github/rosetta/Sentry/Cache")
	InterfaceName    = "com.github.rosetta.Cache"
	IntrospectionXML = "<node><interface name='com.github.rosetta.Cache'>" +
		"<method name='Fetch'><arg type='a(yss)' direction='in'/><arg type='a(yu)' direction='out'/><arg type='a(ussutt)' direction='out'/><arg type='ah' direction='out'/></method>" +
		"<method name='Publish'><arg type='a(sstt)' direction='in'/><arg type='h' direction='in'/><arg type='ay' direction='out'/></method>" +
		"<method name='Remove'><arg type='a(ss)' direction='in'/><arg type='ay' direction='out'/></method>" +
		"</interface><interface name='org.freedesktop.DBus.Introspectable'><method name='Introspect'><arg type='s' direction='out'/></method></interface>" +
		"<interface name='org.freedesktop.DBus.Peer'><method name='Ping'/><method name='GetMachineId'><arg type='s' direction='out'/></method></interface></node>"
)

// Server uses upstream's public Handler and ArgumentDecoder APIs. The ordinary
// reply is sent synchronously here so that reply FDs can close after sendmsg.
// It adds no wire framing, acknowledgement method, or godbus modifications.
type Server struct {
	store  *Store
	socket net.Conn
}

func NewServer(store *Store, socket net.Conn) *Server { return &Server{store, socket} }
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
	case "Fetch", "Publish", "Remove":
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
	case "Introspect":
		return 0
	case "Publish":
		return 2
	default:
		return 1
	}
}
func (m *method) NumReturns() int {
	if m.name == "Fetch" {
		return 3
	}
	return 1
}
func (m *method) ArgumentValue(i int) any {
	switch m.name {
	case "Fetch":
		return []Query{}
	case "Publish":
		if i == 0 {
			return []Publication{}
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
	if m.name != "Fetch" {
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
func (r *request) respond(body []any, err error) {
	if !r.reply {
		return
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
	}
	msg.Headers[dbus.FieldSignature] = dbus.MakeVariant(dbus.SignatureOf(msg.Body...))
	ctx, cancel := context.WithTimeout(r.connection.Context(), 5*time.Second)
	defer cancel()
	if r.socket != nil {
		if err := r.socket.SetWriteDeadline(time.Now().Add(5 * time.Second)); err != nil {
			_ = r.connection.Close()
			return
		}
	}
	// SendWithContext uses upstream's synchronous send path for MethodReply.
	// Its return is used only for FD lifetime, never as proof of remote receipt.
	r.connection.SendWithContext(ctx, msg, nil)
}
func (m *method) Call(args ...any) ([]any, error) {
	r := args[0].(*request)
	defer r.close()
	switch m.name {
	case "Introspect":
		if len(r.body) != 0 {
			r.respond(nil, errors.New("Introspect takes no arguments"))
		} else {
			r.respond([]any{IntrospectionXML}, nil)
		}
	case "Fetch":
		var queries []Query
		err := dbus.Store(r.body, &queries)
		if err != nil {
			r.respond(nil, err)
			break
		}
		var reply *FetchResult
		if m.server.store == nil {
			reply = &FetchResult{Results: make([]Result, len(queries)), Entries: []Entry{}, Files: []*os.File{}}
			for i := range reply.Results {
				reply.Results[i].Status = 3
			}
		} else {
			reply, err = m.server.store.Fetch(queries)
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
	case "Publish":
		var entries []Publication
		var fd dbus.UnixFD
		err := dbus.Store(r.body, &entries, &fd)
		if err != nil {
			r.respond(nil, err)
			break
		}
		var statuses []byte
		if m.server.store == nil {
			statuses = make([]byte, len(entries))
			for i := range statuses {
				statuses[i] = 3
			}
		} else {
			statuses, err = m.server.store.Publish(entries, r.files[fd])
		}
		r.respond([]any{statuses}, err)
	case "Remove":
		var keys []Key
		err := dbus.Store(r.body, &keys)
		if err != nil {
			r.respond(nil, err)
			break
		}
		var statuses []byte
		if m.server.store == nil {
			statuses = make([]byte, len(keys))
			for i := range statuses {
				statuses[i] = 3
			}
		} else {
			statuses, err = m.server.store.Remove(keys)
		}
		r.respond([]any{statuses}, err)
	}
	return nil, nil
}
