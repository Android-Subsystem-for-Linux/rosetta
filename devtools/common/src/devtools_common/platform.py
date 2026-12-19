"""Cross-platform host OS detection, APE argv helper, PollSelector loop, and async CancelToken."""

from __future__ import annotations

import asyncio
import os
import selectors
import signal
from collections.abc import Callable, Coroutine
from typing import Any, TypeVar

_T = TypeVar("_T")


class CancelError(Exception):
    """Raised when CancelToken.race is interrupted by cancellation."""


def is_windows() -> bool:
    """Detect Windows host under Cosmopolitan Python where os.name is always 'posix'."""
    try:
        sysname = os.uname().sysname
    except AttributeError:
        return os.name == "nt"
    return sysname.lower().startswith("windows")


def ape_argv(binary: str, *arguments: str) -> list[str]:
    """Build a cross-platform argv invoking a Fat APE executable without binfmt_misc."""
    if is_windows():
        return [binary, *arguments]
    return ["/bin/sh", binary, *arguments]


def new_poll_event_loop() -> asyncio.SelectorEventLoop:
    """Create an asyncio event loop backed by PollSelector across Linux, macOS, and Windows."""
    return asyncio.SelectorEventLoop(selectors.PollSelector())


def run_poll(coro: Coroutine[Any, Any, _T]) -> _T:
    """Run a coroutine on a fresh PollSelector event loop, cancelling lingering tasks on exit."""
    return asyncio.run(coro, loop_factory=new_poll_event_loop)


class CancelToken:
    """Cooperative asyncio cancellation token with parent-child linking and callbacks."""

    def __init__(self) -> None:
        self._cancelled = False
        self._reason = ""
        self._event: asyncio.Event | None = None
        self._callbacks: list[Callable[[], None]] = []

    def _ensure_event(self) -> asyncio.Event:
        if self._event is None:
            self._event = asyncio.Event()
            if self._cancelled:
                self._event.set()
        return self._event

    @property
    def cancelled(self) -> bool:
        return self._cancelled

    @property
    def reason(self) -> str:
        return self._reason

    def cancel(self, reason: str = "context canceled") -> None:
        if self._cancelled:
            return
        self._cancelled = True
        self._reason = reason
        if self._event is not None:
            self._event.set()
        cbs = list(self._callbacks)
        self._callbacks.clear()
        for cb in cbs:
            try:
                cb()
            except Exception:
                pass

    def add_callback(self, cb: Callable[[], None]) -> Callable[[], None]:
        if self._cancelled:
            try:
                cb()
            except Exception:
                pass
            return lambda: None
        self._callbacks.append(cb)

        def _remove() -> None:
            try:
                self._callbacks.remove(cb)
            except ValueError:
                pass

        return _remove

    async def wait(self) -> None:
        if self._cancelled:
            return
        await self._ensure_event().wait()

    async def sleep(self, seconds: float) -> bool:
        """Sleep up to `seconds`; returns True if full duration elapsed, False if cancelled."""
        if self._cancelled:
            return False
        if seconds <= 0:
            return True
        try:
            await asyncio.wait_for(self._ensure_event().wait(), timeout=seconds)
            return False
        except TimeoutError:
            return not self._cancelled

    @classmethod
    def link(cls, parent: CancelToken | None) -> tuple[CancelToken, Callable[[], None]]:
        child = cls()
        if parent is None:
            return child, (lambda: None)
        unreg = parent.add_callback(lambda: child.cancel(parent.reason or "context canceled"))
        return child, unreg

    @staticmethod
    async def race(
        target: asyncio.Future[_T] | Coroutine[Any, Any, _T],
        cancel: CancelToken | None,
        *,
        timeout: float | None = None,
    ) -> _T:
        """Await `target` racing against optional `cancel` and `timeout`.

        Borrowed Future/Task targets are left untouched on cancellation or timeout so callers
        can run custom cleanup; coroutine targets are wrapped in a task and cancelled on exit.
        """
        if cancel is not None and cancel.cancelled:
            if not isinstance(target, asyncio.Future):
                target.close()
            raise CancelError(cancel.reason or "context canceled")
        if cancel is None and timeout is None:
            return await target
        if isinstance(target, asyncio.Future):
            owned = False
            fut: asyncio.Future[_T] = target
        else:
            owned = True
            fut = asyncio.create_task(target)
        can_task = asyncio.create_task(cancel.wait()) if cancel is not None else None
        wait_set: set[asyncio.Future[Any]] = {fut}
        if can_task is not None:
            wait_set.add(can_task)
        try:
            done, _ = await asyncio.wait(
                wait_set,
                timeout=timeout,
                return_when=asyncio.FIRST_COMPLETED,
            )
            if fut in done:
                return fut.result()
            if can_task is not None and can_task in done:
                raise CancelError(
                    (cancel.reason if cancel is not None else "") or "context canceled"
                )
            raise TimeoutError
        finally:
            if can_task is not None and not can_task.done():
                can_task.cancel()
            if owned and not fut.done():
                fut.cancel()


def install_cancel_signals(
    loop: asyncio.AbstractEventLoop,
    cancel: CancelToken,
) -> Callable[[], None]:
    """Wire SIGINT and SIGTERM into `cancel`, restoring previous handlers on exit."""
    installed_loop_sigs: list[signal.Signals] = []
    previous_handlers: list[tuple[signal.Signals, object]] = []

    def _trigger(sig_name: str) -> None:
        cancel.cancel(sig_name)

    for name in ("SIGINT", "SIGTERM"):
        sig = getattr(signal, name, None)
        if not isinstance(sig, signal.Signals):
            continue
        try:
            loop.add_signal_handler(sig, _trigger, name)
            installed_loop_sigs.append(sig)
        except (NotImplementedError, RuntimeError, ValueError):
            try:
                prev = signal.getsignal(sig)
                signal.signal(
                    sig,
                    lambda _s, _f, n=name: loop.call_soon_threadsafe(_trigger, n),  # type: ignore[misc]
                )
                previous_handlers.append((sig, prev))
            except (OSError, ValueError):
                pass

    def _restore() -> None:
        for sig in installed_loop_sigs:
            try:
                loop.remove_signal_handler(sig)
            except (NotImplementedError, RuntimeError, ValueError):
                pass
        for sig, prev in previous_handlers:
            try:
                signal.signal(sig, prev)  # type: ignore[arg-type]
            except (OSError, ValueError):
                pass

    return _restore
