"""RunscEdge/Attach session: local h2c gRPC server, adb reverse, bootstrap retry, and stdio pump."""

from __future__ import annotations

import hmac
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass
from typing import Protocol

from rosetta.runsc import runsc_pb2

from .adb import Device, ReverseBridge, token_hex
from .grpc import AttachServerStream, Code, GrpcServer, Status, failed, ok
from .io_util import err_line, message_of
from .platform_util import CancelToken

_BOOTSTRAP_DEADLINE_SEC = 90.0
_RETRY_DELAY_SEC = 0.25
STDIN_CHUNK_BYTES = 16 * 1024


class ReadableInput(Protocol):
    """Blocking binary input source pumped into DownFrame.stdin in 16 KiB chunks."""

    def read(self, size: int) -> bytes: ...


@dataclass
class EdgeSessionOptions:
    start: runsc_pb2.Start
    serial: str
    input_source: ReadableInput | None
    write_stdout: Callable[[bytes], None]
    write_stderr: Callable[[bytes], None]
    close_stdout: Callable[[], bool] | None = None
    start_supervisor: Callable[[CancelToken], None] | None = None
    token: str | None = None


class EdgeSession:
    """Manages one RunscEdge.Attach lifecycle with reconnect before Start commit."""

    def __init__(self, options: EdgeSessionOptions) -> None:
        self._options = options
        self.token: str = options.token if options.token is not None else token_hex()
        self._bridge = ReverseBridge(Device(options.serial))
        self._server = GrpcServer(self._handle_attach)

        self._cond = threading.Condition()
        self._accepted = False
        self._committed = False
        self._terminal = False
        self._active = False
        self._retry_pending = False
        self._finished = False
        self._finished_code = 1

    @property
    def is_committed(self) -> bool:
        with self._cond:
            return self._committed

    @property
    def is_finished(self) -> bool:
        with self._cond:
            return self._finished

    def mark_accepted(self) -> None:
        with self._cond:
            self._accepted = True
            self._cond.notify_all()

    def start_server(self, port: int = 0) -> int:
        return self._server.start(port)

    def stop_server(self, *, graceful: bool = True) -> None:
        self._server.stop(graceful=graceful)

    def wait_finished(self, cancel: CancelToken) -> int:
        return self._wait_for_finish(cancel)

    def run(self, cancel: CancelToken) -> int:
        port = self._server.start(0)
        graceful = False
        try:
            code = self._run_session(cancel, port)
            with self._cond:
                graceful = self._finished
            return code
        finally:
            self._server.stop(graceful=graceful)
            try:
                self._bridge.close()
            except Exception as exc:
                err_line("runsc 隧道释放失败: " + message_of(exc))

    def _run_session(self, cancel: CancelToken, port: int) -> int:
        bootstrap_cancel, unlink = CancelToken.link(cancel)
        deadline = time.monotonic() + _BOOTSTRAP_DEADLINE_SEC
        timer = threading.Timer(
            _BOOTSTRAP_DEADLINE_SEC,
            lambda: bootstrap_cancel.cancel("context deadline exceeded"),
        )
        timer.daemon = True
        timer.start()
        try:
            try:
                self._bridge.open(port, bootstrap_cancel)
            except Exception as exc:
                self._write_stderr_line("runsc adb 接入失败: " + message_of(exc))
                return 1
            try:
                self._attach_with_bootstrap(bootstrap_cancel)
            except Exception as exc:
                self._write_stderr_line("runsc 引导失败: " + message_of(exc))
                return 1
            self.mark_accepted()

            unreg_cancel = cancel.add_callback(self._notify_cond)
            try:
                while True:
                    with self._cond:
                        if self._committed:
                            break
                        if self._finished:
                            return self._finished_code
                        if cancel.cancelled:
                            self._write_stderr_line("runsc 回拨未接入: context canceled")
                            return 1
                        remaining = deadline - time.monotonic()
                        if remaining <= 0:
                            self._write_stderr_line("runsc 回拨未接入: context deadline exceeded")
                            return 1
                        if self._retry_pending:
                            self._retry_pending = False
                            should_retry = True
                        else:
                            should_retry = False
                            self._cond.wait(timeout=remaining)

                    if should_retry:
                        if not bootstrap_cancel.sleep(_RETRY_DELAY_SEC):
                            continue
                        if self.is_committed or self.is_finished:
                            continue
                        try:
                            self._attach_with_bootstrap(bootstrap_cancel)
                        except Exception as exc:
                            if not self.is_committed:
                                self._write_stderr_line("runsc 重新接入失败: " + message_of(exc))
                                return 1
            finally:
                unreg_cancel()
        finally:
            timer.cancel()
            unlink()

        return self._wait_for_finish(cancel)

    def _attach_with_bootstrap(self, cancel: CancelToken) -> None:
        while True:
            with self._cond:
                if self._committed or self._finished:
                    return
            outcome = self._bridge.attach(self.token, cancel)
            if outcome == "accepted":
                return
            if self._options.start_supervisor is not None:
                self._options.start_supervisor(cancel)
            else:
                self._bridge.device.start_supervisor(cancel)
            if not cancel.sleep(_RETRY_DELAY_SEC):
                raise RuntimeError(cancel.reason or "context canceled")

    def _wait_for_finish(self, cancel: CancelToken) -> int:
        unreg = cancel.add_callback(self._notify_cond)
        try:
            with self._cond:
                while not self._finished and not cancel.cancelled:
                    self._cond.wait()
                if self._finished:
                    return self._finished_code
                return 1
        finally:
            unreg()

    def _notify_cond(self) -> None:
        with self._cond:
            self._cond.notify_all()

    def _write_stderr_line(self, message: str) -> None:
        try:
            self._options.write_stderr((message + "\n").encode("utf-8"))
        except Exception:
            pass

    def _claim(self, tokens: list[str]) -> Status:
        if len(tokens) != 1 or not hmac.compare_digest(
            tokens[0].encode("utf-8"), self.token.encode("utf-8")
        ):
            return failed(Code.UNAUTHENTICATED, "runsc 接入令牌校验失败")
        with self._cond:
            if self._committed or self._terminal:
                return failed(Code.ALREADY_EXISTS, "runsc 接入会话已提交或结束")
            if self._active:
                return failed(Code.ABORTED, "runsc 启动流仍被占用")
            self._active = True
        return ok()

    def _release(self, code: int, terminal: bool, error: str) -> None:
        with self._cond:
            self._active = False
            became_terminal = terminal or self._committed
            self._terminal = became_terminal
            if became_terminal:
                if error:
                    self._write_stderr_line("runsc 接入流中断: " + error)
                if not self._finished:
                    self._finished = True
                    self._finished_code = code
            else:
                self._retry_pending = True
            self._cond.notify_all()

    def _wait_accepted(self, stream: AttachServerStream) -> bool:
        unreg = stream.cancel.add_callback(self._notify_cond)
        try:
            with self._cond:
                while not self._accepted and not stream.cancel.cancelled:
                    self._cond.wait()
                return self._accepted
        finally:
            unreg()

    def _handle_attach(self, stream: AttachServerStream) -> Status:
        claim = self._claim(stream.tokens)
        if claim.code != Code.OK:
            return claim

        code = 1
        terminal = False
        release_error = ""
        started = False
        failing = False
        stdout_closed = False
        stop_input: Callable[[], None] = lambda: None

        def _finish_and_release(status: Status) -> Status:
            stop_input()
            stream.finish(status)
            self._release(code, terminal, release_error)
            return status

        while True:
            recv = stream.recv()
            if recv.frame is None:
                release_error = recv.error or "EOF"
                return _finish_and_release(failed(Code.UNAVAILABLE, release_error))

            # Only transport disconnect prior to committing Start permits retry on a new stream.
            terminal = True
            frame = recv.frame
            kind = frame.WhichOneof("kind")

            if kind == "supervisor_connected":
                if started or failing:
                    release_error = "runsc SupervisorConnected 阶段非法"
                    return _finish_and_release(failed(Code.INVALID_ARGUMENT, release_error))
                if not self._wait_accepted(stream):
                    terminal = False
                    release_error = "context canceled"
                    return _finish_and_release(failed(Code.CANCELLED, release_error))
                with self._cond:
                    self._committed = True
                    self._cond.notify_all()
                started = True
                start_frame = runsc_pb2.DownFrame(start=self._options.start)
                if not stream.send(start_frame):
                    release_error = "runsc 下发启动命令失败"
                    return _finish_and_release(failed(Code.UNAVAILABLE, release_error))
                stop_input = self._start_input(stream)

            elif kind == "stdout":
                if not started or stdout_closed:
                    release_error = "runsc stdout 阶段非法"
                    return _finish_and_release(failed(Code.INVALID_ARGUMENT, release_error))
                try:
                    self._options.write_stdout(frame.stdout)
                except Exception as exc:
                    release_error = message_of(exc)
                    return _finish_and_release(failed(Code.INTERNAL, release_error))

            elif kind == "stdout_eof":
                if (
                    not started
                    or stdout_closed
                    or self._options.close_stdout is None
                    or frame.stdout_eof is not True
                ):
                    release_error = "runsc stdout_eof 阶段非法"
                    return _finish_and_release(failed(Code.INVALID_ARGUMENT, release_error))
                stdout_closed = True
                try:
                    if not self._options.close_stdout():
                        release_error = "runsc 关闭输出失败"
                        return _finish_and_release(failed(Code.INTERNAL, release_error))
                except Exception as exc:
                    release_error = message_of(exc)
                    return _finish_and_release(failed(Code.INTERNAL, release_error))

            elif kind == "stderr":
                if not started:
                    release_error = "runsc 启动期间收到 stderr"
                    return _finish_and_release(failed(Code.INVALID_ARGUMENT, release_error))
                try:
                    self._options.write_stderr(frame.stderr)
                except Exception as exc:
                    release_error = message_of(exc)
                    return _finish_and_release(failed(Code.INTERNAL, release_error))

            elif kind == "error":
                msg = frame.error.message
                if not msg:
                    release_error = "runsc 错误消息为空"
                    return _finish_and_release(failed(Code.INVALID_ARGUMENT, release_error))
                try:
                    self._options.write_stderr((msg + "\n").encode("utf-8"))
                except Exception as exc:
                    release_error = message_of(exc)
                    return _finish_and_release(failed(Code.INTERNAL, release_error))
                failing = True

            elif kind == "exit":
                exit_code = int(frame.exit.code)
                if (
                    not started
                    or failing
                    or (self._options.close_stdout is not None and not stdout_closed)
                ) and exit_code == 0:
                    release_error = "runsc 启动失败或错误之后收到成功退出码"
                    return _finish_and_release(failed(Code.INVALID_ARGUMENT, release_error))
                code = exit_code
                release_error = ""
                return _finish_and_release(ok())

            else:
                release_error = "runsc 收到空的输出消息"
                return _finish_and_release(failed(Code.INVALID_ARGUMENT, release_error))

            terminal = failing

    def _start_input(self, stream: AttachServerStream) -> Callable[[], None]:
        src = self._options.input_source
        if src is None:
            stream.send(runsc_pb2.DownFrame(stdin_eof=True))
            return lambda: None

        stopped = threading.Event()

        def _pump() -> None:
            try:
                while not stopped.is_set() and not stream.cancel.cancelled:
                    chunk = src.read(STDIN_CHUNK_BYTES)
                    if stopped.is_set() or stream.cancel.cancelled:
                        return
                    if not chunk:
                        stream.send(runsc_pb2.DownFrame(stdin_eof=True))
                        return
                    if not stream.send(runsc_pb2.DownFrame(stdin=chunk)):
                        return
            except Exception:
                if not stopped.is_set() and not stream.cancel.cancelled:
                    stream.send(runsc_pb2.DownFrame(stdin_eof=True))

        t = threading.Thread(target=_pump, name="devtools-stdin-pump", daemon=True)
        t.start()
        return stopped.set
