// 独立诊断库:用于确认 Go 运行时与 ART、Rust 执行端的信号共存。
package main

import "C"

import (
	"os"
	"os/signal"
	"runtime"
	"sync"
	"syscall"
	"time"
)

var startOnce sync.Once
var stopOnce sync.Once
var stop = make(chan struct{})
var stopped = make(chan struct{})

//go:noinline
func nilFault() (recovered bool) {
	defer func() { recovered = recover() != nil }()
	var address *byte
	*address = 1
	return false
}

//export DbtGoProbeStart
func DbtGoProbeStart() C.int {
	// 导出调用等待 c-shared runtime 初始化完成,不能以 dlopen 返回
	// 冒充 Go 已经接管信号。先后加载两种次序都在 DBT 前后执行。
	if !nilFault() {
		return 1
	}
	notifications := make(chan os.Signal, 1)
	// ART 使用 SIGUSR1 做 GC/挂起,诊断通知沿用产品的 SIGUSR2。
	signal.Notify(notifications, syscall.SIGUSR2)
	defer signal.Stop(notifications)
	if err := syscall.Kill(os.Getpid(), syscall.SIGUSR2); err != nil {
		return 2
	}
	select {
	case <-notifications:
	case <-time.After(5 * time.Second):
		return 3
	}
	startOnce.Do(func() {
		go func() {
			defer close(stopped)
			ticker := time.NewTicker(10 * time.Millisecond)
			defer ticker.Stop()
			for {
				select {
				case <-stop:
					return
				case <-ticker.C:
					bytes := make([]byte, 1<<20)
					bytes[len(bytes)-1] = 1
					runtime.GC()
					runtime.KeepAlive(bytes)
				}
			}
		}()
	})
	return 0
}

//export DbtGoProbeStop
func DbtGoProbeStop() C.int {
	stopOnce.Do(func() { close(stop) })
	select {
	case <-stopped:
		return 0
	case <-time.After(5 * time.Second):
		return 4
	}
}

func main() {}
