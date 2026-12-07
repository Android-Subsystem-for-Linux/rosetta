"""Cross-platform host detection and cooperative cancellation primitives."""

from __future__ import annotations

import os
import threading
from collections.abc import Callable


def is_windows() -> bool:
    """Detect Windows host under Cosmopolitan Python (where os.name is always 'posix')."""
    uname_fn = getattr(os, "uname", None)
    if uname_fn is None:
        return False
    sysname = str(uname_fn().sysname).lower()
    return sysname.startswith("windows")


class CancelToken:
    """Thread-safe cancellation token supporting callbacks and parent chaining."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._event = threading.Event()
        self._reason: str = ""
        self._callbacks: list[Callable[[], None]] = []

    @property
    def cancelled(self) -> bool:
        return self._event.is_set()

    def is_cancelled(self) -> bool:
        return self._event.is_set()

    @property
    def reason(self) -> str:
        with self._lock:
            return self._reason

    def cancel(self, reason: str = "context canceled") -> None:
        callbacks: list[Callable[[], None]]
        with self._lock:
            if self._event.is_set():
                return
            self._reason = reason
            self._event.set()
            callbacks = list(self._callbacks)
            self._callbacks.clear()
        for cb in callbacks:
            try:
                cb()
            except Exception:
                pass

    def add_callback(self, callback: Callable[[], None]) -> Callable[[], None]:
        """Register callback invoked on cancellation; returns an idempotent unregister fn."""
        already = False
        with self._lock:
            if self._event.is_set():
                already = True
            else:
                self._callbacks.append(callback)
        if already:
            try:
                callback()
            except Exception:
                pass
            return lambda: None

        def _remove() -> None:
            with self._lock:
                try:
                    self._callbacks.remove(callback)
                except ValueError:
                    pass

        return _remove

    def wait(self, timeout: float | None = None) -> bool:
        """Wait until cancelled or timeout elapses; returns True if cancelled."""
        return self._event.wait(timeout)

    def sleep(self, seconds: float) -> bool:
        """Sleep up to `seconds`; returns True if full sleep completed, False if cancelled."""
        if seconds <= 0:
            return not self._event.is_set()
        return not self._event.wait(seconds)

    @classmethod
    def link(cls, *parents: CancelToken | None) -> tuple[CancelToken, Callable[[], None]]:
        """Create a child token cancelled whenever any non-None parent cancels."""
        child = cls()
        unregisters: list[Callable[[], None]] = []
        for parent in parents:
            if parent is None:
                continue

            def _make_cb(p: CancelToken) -> Callable[[], None]:
                return lambda: child.cancel(p.reason or "context canceled")

            unregisters.append(parent.add_callback(_make_cb(parent)))

        def _cleanup() -> None:
            for unreg in unregisters:
                unreg()
            unregisters.clear()

        return child, _cleanup
