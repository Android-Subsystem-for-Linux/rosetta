// Fixtures reproduce upstream host IPC prerequisites, outside the guest.
package main

import (
	"fmt"
	"io"
	"net"
	"os"
	"os/signal"
	"path/filepath"
	"syscall"
	"time"
)

type fixtures struct {
	root string
	mode string
	fds  []int
}

func (f *fixtures) run() error {
	if err := os.MkdirAll(f.root, 0755); err != nil {
		return err
	}
	switch f.mode {
	case "uds", "connector":
		for _, protocol := range []string{"stream", "seqpacket"} {
			dir := filepath.Join(f.root, protocol)
			if err := os.MkdirAll(dir, 0755); err != nil {
				return err
			}
			network := "unix"
			kind := syscall.SOCK_STREAM
			if protocol == "seqpacket" {
				network = "unixpacket"
				kind = syscall.SOCK_SEQPACKET
			}
			if f.mode == "connector" {
				for _, name := range []string{"created-in-sandbox", "created-in-sandbox-epoll"} {
					go f.connect(network, filepath.Join(dir, name))
				}
			} else {
				fd, err := syscall.Socket(syscall.AF_UNIX, kind|syscall.SOCK_CLOEXEC, 0)
				if err != nil {
					return err
				}
				f.fds = append(f.fds, fd)
				if err := syscall.Bind(fd, &syscall.SockaddrUnix{Name: filepath.Join(dir, "nonlistening")}); err != nil {
					return err
				}
				listener, err := net.ListenUnix(network, &net.UnixAddr{Name: filepath.Join(dir, "echo"), Net: network})
				if err != nil {
					return err
				}
				go func() {
					for {
						c, err := listener.AcceptUnix()
						if err != nil {
							return
						}
						go func() { defer c.Close(); _, _ = io.Copy(c, c) }()
					}
				}()
			}
		}
		if f.mode == "uds" {
			dir := filepath.Join(f.root, "dgram")
			if err := os.MkdirAll(dir, 0755); err != nil {
				return err
			}
			conn, err := net.ListenUnixgram("unixgram", &net.UnixAddr{Name: filepath.Join(dir, "null"), Net: "unixgram"})
			if err != nil {
				return err
			}
			go func() {
				b := make([]byte, 512)
				for {
					if _, _, err := conn.ReadFromUnix(b); err != nil {
						return
					}
				}
			}()
		}
	case "fifo":
		for _, name := range []string{"in", "out"} {
			p := filepath.Join(f.root, name)
			if err := syscall.Mkfifo(p, 0644); err != nil {
				return err
			}
			go f.pipe(p, name == "in")
		}
	default:
		return fmt.Errorf("unknown fixture %q", f.mode)
	}
	fmt.Println("READY", f.root)
	return nil
}
func (f *fixtures) connect(network, path string) {
	for {
		c, err := net.DialUnix(network, nil, &net.UnixAddr{Name: path, Net: network})
		if err != nil {
			time.Sleep(10 * time.Millisecond)
			continue
		}
		_, _ = io.Copy(c, c)
		_ = c.Close()
		return
	}
}
func (f *fixtures) pipe(path string, write bool) {
	flag := os.O_RDONLY
	if write {
		flag = os.O_WRONLY
	}
	file, err := os.OpenFile(path, flag, 0)
	if err != nil {
		return
	}
	defer file.Close()
	var b [1]byte
	for i := 0; ; i++ {
		if write {
			b[0] = byte(i)
			if _, err := file.Write(b[:]); err != nil {
				return
			}
		} else {
			if _, err := io.ReadFull(file, b[:]); err != nil {
				return
			}
			if b[0] != byte(i) {
				fmt.Fprintf(os.Stderr, "FIFO byte mismatch: %d vs %d\n", b[0], byte(i))
				return
			}
		}
	}
}
func main() {
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "usage: upstream-fixtures uds|connector|fifo private-short-path")
		os.Exit(2)
	}
	f := fixtures{mode: os.Args[1], root: os.Args[2]}
	defer os.RemoveAll(f.root)
	if err := f.run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	ch := make(chan os.Signal, 1)
	signal.Notify(ch, syscall.SIGTERM, syscall.SIGINT)
	<-ch
	for _, fd := range f.fds {
		_ = syscall.Close(fd)
	}
}
