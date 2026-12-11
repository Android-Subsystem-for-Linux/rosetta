"""RunscEdge/Attach session backed by grpclib.server.Server and generated RunscEdgeBase."""

from __future__ import annotations

import asyncio
import hmac
import socket
import time
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Protocol, override

from grpclib.config import Configuration
from grpclib.const import Status
from grpclib.exceptions import GRPCError, ProtocolError, StreamTerminatedError
from grpclib.server import Server, Stream
from rosetta.runsc import runsc_grpc, runsc_pb2

from .adb import Device, ReverseBridge, token_hex
from .io_util import err_line, message_of
from .net_addr import listen_tcp_socket
from .platform_util import CancelToken

_BOOTSTRAP_DEADLINE_SEC = 90.0
_RETRY_DELAY_SEC = 0.25
STDIN_CHUNK_BYTES = 16 * 1024
_SERVER_CONFIG = Configuration(
    http2_connection_window_size=4 * 1024 * 1024,
    http2_stream_window_size=1024 * 1024,
)


class AsyncReadableInput(Protocol):
    """Async binary input source pumped into DownFrame.stdin in 16 KiB chunks."""

    async def read(self, size: int) -> bytes: ...
    def close(self) -> None: ...


@dataclass
class EdgeSessionOptions:
    start: runsc_pb2.Start
    serial: str
    input_source: AsyncReadableInput | None
    write_stdout: Callable[[bytes], None | Awaitable[None]]
    write_stderr: Callable[[bytes], None | Awaitable[None]]
    close_stdout: Callable[[], bool | Awaitable[bool]] | None = None
    start_supervisor: Callable[[CancelToken], Awaitable[None]] | None = None
    token: str | None = None


async def _maybe_await_none(res: None | Awaitable[None]) -> None:
    if res is not None:
        await res


async def _maybe_await_bool(res: bool | Awaitable[bool]) -> bool:
    if isinstance(res, bool):
        return res
    return await res


class _RunscEdgeService(runsc_grpc.RunscEdgeBase):
    """Generated RunscEdgeBase implementation delegating Attach to an EdgeSession."""

    def __init__(self, session: EdgeSession) -> None:
        self._session = session

    @override
    async def Attach(
        self,
        stream: Stream[runsc_pb2.UpFrame, runsc_pb2.DownFrame],
    ) -> None:
        await self._session._handle_attach(stream)


class EdgeSession:
    """Manages one RunscEdge.Attach lifecycle with reconnect before Start commit."""

    def __init__(self, options: EdgeSessionOptions) -> None:
        self._options = options
        self.token: str = options.token if options.token is not None else token_hex()
        self._bridge = ReverseBridge(Device(options.serial))
        self._service = _RunscEdgeService(self)
        self._server: Server | None = None
        self._listen_sock: socket.socket | None = None
        self._session_cancel: CancelToken | None = None

        self._state_changed = asyncio.Event()
        self._accepted_event = asyncio.Event()
        self._finished_event = asyncio.Event()

        self._accepted = False
        self._committed = False
        self._terminal = False
        self._active = False
        self._retry_pending = False
        self._finished = False
        self._finished_code = 1

    @property
    def is_committed(self) -> bool:
        return self._committed

    @property
    def is_finished(self) -> bool:
        return self._finished

    def mark_accepted(self) -> None:
        self._accepted = True
        self._accepted_event.set()
        self._pulse()

    def _pulse(self) -> None:
        self._state_changed.set()
        self._state_changed = asyncio.Event()

    async def start_server(self, port: int = 0) -> int:
        sock, _host, bound_port = listen_tcp_socket("127.0.0.1", port, backlog=16)
        server = Server([self._service], config=_SERVER_CONFIG)
        try:
            await server.start(sock=sock)
        except Exception:
            try:
                sock.close()
            except OSError:
                pass
            raise
        self._listen_sock = sock
        self._server = server
        return bound_port

    async def stop_server(self, *, graceful: bool = True) -> None:
        server = self._server
        sock = self._listen_sock
        self._server = None
        self._listen_sock = None
        if server is not None:
            server.close()
            # When finishing gracefully, let Android's OkHttp client finish reading OK trailers
            # and execute channel.shutdownNow() before removing `adb reverse`; otherwise a
            # reconnect packet arriving after `adb reverse --remove` crashes host adb (adb.cpp:526).
            wait_budget = 2.0 if graceful else 0.2
            try:
                await asyncio.wait_for(server.wait_closed(), timeout=wait_budget)
            except TimeoutError:
                raw_srv = server._server
                if raw_srv is not None:
                    close_clients = getattr(raw_srv, "close_clients", None)
                    if callable(close_clients):
                        close_clients()
                    abort_clients = getattr(raw_srv, "abort_clients", None)
                    try:
                        await asyncio.wait_for(server.wait_closed(), timeout=0.25)
                    except TimeoutError:
                        if callable(abort_clients):
                            abort_clients()
        if sock is not None:
            try:
                sock.close()
            except OSError:
                pass

    async def wait_finished(self, cancel: CancelToken) -> int:
        if self._finished:
            return self._finished_code
        if cancel.cancelled:
            return 1
        fin_task = asyncio.create_task(self._finished_event.wait())
        can_task = asyncio.create_task(cancel.wait())
        try:
            await asyncio.wait({fin_task, can_task}, return_when=asyncio.FIRST_COMPLETED)
        finally:
            for t in (fin_task, can_task):
                if not t.done():
                    t.cancel()
        return self._finished_code if self._finished_event.is_set() else 1

    async def run(self, cancel: CancelToken) -> int:
        self._session_cancel = cancel
        port = await self.start_server(0)
        graceful = False
        try:
            code = await self._run_session(cancel, port)
            graceful = self._finished and not cancel.cancelled
            return code
        finally:
            await self.stop_server(graceful=graceful)
            try:
                await self._bridge.close()
            except Exception as exc:
                err_line("runsc 隧道释放失败: " + message_of(exc))

    async def _run_session(self, cancel: CancelToken, port: int) -> int:
        bootstrap_cancel, unlink = CancelToken.link(cancel)
        deadline = time.monotonic() + _BOOTSTRAP_DEADLINE_SEC
        loop = asyncio.get_running_loop()
        timer = loop.call_later(
            _BOOTSTRAP_DEADLINE_SEC,
            lambda: bootstrap_cancel.cancel("context deadline exceeded"),
        )
        try:
            try:
                await self._bridge.open(port, bootstrap_cancel)
            except Exception as exc:
                await self._write_stderr_line("runsc adb 接入失败: " + message_of(exc))
                return 1
            try:
                await self._bridge.attach(self.token, bootstrap_cancel)
            except Exception as exc:
                await self._write_stderr_line("runsc 引导失败: " + message_of(exc))
                return 1
            self.mark_accepted()

            unreg_cancel = cancel.add_callback(self._pulse)
            try:
                while True:
                    if self._committed:
                        break
                    if self._finished:
                        return self._finished_code
                    if cancel.cancelled:
                        await self._write_stderr_line("runsc 回拨未接入: context canceled")
                        return 1
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        await self._write_stderr_line(
                            "runsc 回拨未接入: context deadline exceeded"
                        )
                        return 1
                    if self._retry_pending:
                        self._retry_pending = False
                        if not await bootstrap_cancel.sleep(_RETRY_DELAY_SEC):
                            continue
                        if self._is_settled():
                            continue
                        try:
                            await self._bridge.attach(self.token, bootstrap_cancel)
                        except Exception as exc:
                            if not self._committed:
                                await self._write_stderr_line(
                                    "runsc 重新接入失败: " + message_of(exc)
                                )
                                return 1
                        continue

                    waiter = self._state_changed
                    try:
                        await asyncio.wait_for(waiter.wait(), timeout=remaining)
                    except TimeoutError:
                        pass
            finally:
                unreg_cancel()
        finally:
            timer.cancel()
            unlink()

        return await self.wait_finished(cancel)

    async def _write_stderr_line(self, message: str) -> None:
        try:
            await _maybe_await_none(self._options.write_stderr((message + "\n").encode("utf-8")))
        except Exception:
            pass

    def _is_settled(self) -> bool:
        return self._committed or self._finished

    def _claim(self, stream: Stream[runsc_pb2.UpFrame, runsc_pb2.DownFrame]) -> None:
        raw_tokens: list[str] = []
        if stream.metadata is not None:
            for val in stream.metadata.getall("x-rosetta-token", []):
                if isinstance(val, str):
                    raw_tokens.append(val)
                else:
                    raw_tokens.append(val.decode("utf-8", errors="replace"))

        if len(raw_tokens) != 1 or not hmac.compare_digest(
            raw_tokens[0].encode("utf-8"), self.token.encode("utf-8")
        ):
            raise GRPCError(Status.UNAUTHENTICATED, "runsc 接入令牌校验失败")
        if self._committed or self._terminal:
            raise GRPCError(Status.ALREADY_EXISTS, "runsc 接入会话已提交或结束")
        if self._active:
            raise GRPCError(Status.ABORTED, "runsc 启动流仍被占用")
        self._active = True

    async def _release(self, code: int, terminal: bool, error: str) -> None:
        self._active = False
        became_terminal = terminal or self._committed
        self._terminal = became_terminal
        if became_terminal:
            if error:
                await self._write_stderr_line("runsc 接入流中断: " + error)
            if not self._finished:
                self._finished = True
                self._finished_code = code
                self._finished_event.set()
        else:
            self._retry_pending = True
        self._pulse()

    async def _handle_attach(
        self,
        stream: Stream[runsc_pb2.UpFrame, runsc_pb2.DownFrame],
    ) -> None:
        self._claim(stream)

        code = 1
        terminal = False
        release_error = ""
        started = False
        failing = False
        start_rejected = False
        stdout_closed = False
        input_task: asyncio.Task[None] | None = None

        completed = False

        async def _finish_and_release(status: Status, status_msg: str = "") -> None:
            nonlocal completed
            completed = True
            if self._options.input_source is not None:
                try:
                    self._options.input_source.close()
                except Exception:
                    pass
            if input_task is not None and not input_task.done():
                input_task.cancel()
                try:
                    await input_task
                except (asyncio.CancelledError, Exception):
                    pass
            try:
                await stream.send_trailing_metadata(
                    status=status,
                    status_message=status_msg or None,
                )
            except BaseException:
                pass
            # Defer release until the next loop tick so Attach() returns cleanly out of grpclib's
            # request_handler before EdgeSession.run() calls server.close().
            loop = asyncio.get_running_loop()
            rel_code, rel_terminal, rel_err = code, terminal, release_error
            loop.call_soon(
                lambda: asyncio.create_task(self._release(rel_code, rel_terminal, rel_err))
            )

        try:
            while True:
                try:
                    frame = await stream.recv_message()
                except (StreamTerminatedError, ProtocolError, OSError) as exc:
                    release_error = message_of(exc) or "EOF"
                    await _finish_and_release(Status.UNAVAILABLE, release_error)
                    return

                if frame is None:
                    release_error = "EOF"
                    await _finish_and_release(Status.UNAVAILABLE, release_error)
                    return

                # Only transport disconnect prior to committing Start permits retry on a new stream.
                terminal = True
                kind = frame.WhichOneof("kind")

                if kind == "start_supervisor":
                    if started or failing or start_rejected:
                        release_error = "runsc 启动请求阶段非法"
                        await _finish_and_release(Status.INVALID_ARGUMENT, release_error)
                        return
                    success = True
                    start_error = ""
                    start_cancel = self._session_cancel or CancelToken()
                    try:
                        if self._options.start_supervisor is not None:
                            await self._options.start_supervisor(start_cancel)
                        else:
                            await self._bridge.device.start_supervisor(start_cancel)
                    except Exception as exc:
                        success = False
                        start_error = message_of(exc)
                        start_rejected = True
                    terminal = False
                    try:
                        await stream.send_message(
                            runsc_pb2.DownFrame(
                                supervisor_start_result=runsc_pb2.SupervisorStartResult(
                                    success=success,
                                    error=start_error,
                                )
                            )
                        )
                    except Exception:
                        release_error = "runsc 下发启动结果失败"
                        await _finish_and_release(Status.UNAVAILABLE, release_error)
                        return

                elif kind == "supervisor_connected":
                    if started or failing or start_rejected:
                        release_error = "runsc SupervisorConnected 阶段非法"
                        await _finish_and_release(Status.INVALID_ARGUMENT, release_error)
                        return
                    if not self._accepted:
                        await self._accepted_event.wait()
                    self._committed = True
                    self._pulse()
                    started = True
                    try:
                        await stream.send_message(runsc_pb2.DownFrame(start=self._options.start))
                    except Exception:
                        release_error = "runsc 下发启动命令失败"
                        await _finish_and_release(Status.UNAVAILABLE, release_error)
                        return
                    input_task = self._start_input(stream)

                elif kind == "stdout":
                    if not started or stdout_closed:
                        release_error = "runsc stdout 阶段非法"
                        await _finish_and_release(Status.INVALID_ARGUMENT, release_error)
                        return
                    try:
                        await _maybe_await_none(self._options.write_stdout(frame.stdout))
                    except Exception as exc:
                        release_error = message_of(exc)
                        await _finish_and_release(Status.INTERNAL, release_error)
                        return

                elif kind == "stdout_eof":
                    if (
                        not started
                        or stdout_closed
                        or self._options.close_stdout is None
                        or frame.stdout_eof is not True
                    ):
                        release_error = "runsc stdout_eof 阶段非法"
                        await _finish_and_release(Status.INVALID_ARGUMENT, release_error)
                        return
                    stdout_closed = True
                    try:
                        if not await _maybe_await_bool(self._options.close_stdout()):
                            release_error = "runsc 关闭输出失败"
                            await _finish_and_release(Status.INTERNAL, release_error)
                            return
                    except Exception as exc:
                        release_error = message_of(exc)
                        await _finish_and_release(Status.INTERNAL, release_error)
                        return

                elif kind == "stderr":
                    if not started:
                        release_error = "runsc 启动期间收到 stderr"
                        await _finish_and_release(Status.INVALID_ARGUMENT, release_error)
                        return
                    try:
                        await _maybe_await_none(self._options.write_stderr(frame.stderr))
                    except Exception as exc:
                        release_error = message_of(exc)
                        await _finish_and_release(Status.INTERNAL, release_error)
                        return

                elif kind == "error":
                    msg = frame.error.message
                    if not msg:
                        release_error = "runsc 错误消息为空"
                        await _finish_and_release(Status.INVALID_ARGUMENT, release_error)
                        return
                    try:
                        await _maybe_await_none(
                            self._options.write_stderr((msg + "\n").encode("utf-8"))
                        )
                    except Exception as exc:
                        release_error = message_of(exc)
                        await _finish_and_release(Status.INTERNAL, release_error)
                        return
                    failing = True

                elif kind == "exit":
                    exit_code = int(frame.exit.code)
                    if (
                        not started
                        or failing
                        or (self._options.close_stdout is not None and not stdout_closed)
                    ) and exit_code == 0:
                        release_error = "runsc 启动失败或错误之后收到成功退出码"
                        await _finish_and_release(Status.INVALID_ARGUMENT, release_error)
                        return
                    code = exit_code
                    release_error = ""
                    await _finish_and_release(Status.OK)
                    return

                else:
                    release_error = "runsc 收到空的输出消息"
                    await _finish_and_release(Status.INVALID_ARGUMENT, release_error)
                    return

                terminal = failing
        except asyncio.CancelledError:
            if not completed:
                if self._options.input_source is not None:
                    try:
                        self._options.input_source.close()
                    except Exception:
                        pass
                if input_task is not None and not input_task.done():
                    input_task.cancel()
                await self._release(1, terminal, release_error or "context canceled")
            raise

    def _start_input(
        self,
        stream: Stream[runsc_pb2.UpFrame, runsc_pb2.DownFrame],
    ) -> asyncio.Task[None]:
        src = self._options.input_source

        async def _pump() -> None:
            if src is None:
                try:
                    await stream.send_message(runsc_pb2.DownFrame(stdin_eof=True))
                except Exception:
                    pass
                return
            try:
                while True:
                    chunk = await src.read(STDIN_CHUNK_BYTES)
                    if not chunk:
                        await stream.send_message(runsc_pb2.DownFrame(stdin_eof=True))
                        return
                    await stream.send_message(runsc_pb2.DownFrame(stdin=chunk))
            except asyncio.CancelledError:
                raise
            except Exception:
                try:
                    await stream.send_message(runsc_pb2.DownFrame(stdin_eof=True))
                except Exception:
                    pass

        return asyncio.create_task(_pump())
