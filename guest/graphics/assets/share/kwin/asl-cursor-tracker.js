// KWin 6 script: forwards the global screen geometry of ASL's invisible 1x1 overlay
// `InputPanelV1Window` (`win.inputMethod === true`) to `asl-guest-agent --kwin-im` over session
// D-Bus so the Android host can pan occluded text fields above the soft keyboard.
(function () {
    const SERVICE = "org.asl.CursorTracker";
    const PATH = "/org/asl/CursorTracker";
    const IFACE = "org.asl.CursorTracker";
    const tracked = new Set();

    function emitGeometry(win) {
        if (!win || !win.inputMethod) {
            return;
        }
        const g = win.frameGeometry;
        const s = workspace.virtualScreenSize;
        if (!g || !s || g.width <= 0 || g.height <= 0 || s.width <= 0 || s.height <= 0) {
            return;
        }
        callDBus(
            SERVICE,
            PATH,
            IFACE,
            "ReportCursor",
            Math.round(g.x),
            Math.round(g.y),
            Math.round(g.width),
            Math.round(g.height),
            Math.round(s.width),
            Math.round(s.height)
        );
    }

    function attach(win) {
        if (!win || !win.inputMethod || tracked.has(win)) {
            return;
        }
        tracked.add(win);
        win.frameGeometryChanged.connect(function () {
            emitGeometry(win);
        });
        if (win.closed) {
            win.closed.connect(function () {
                tracked.delete(win);
            });
        }
        emitGeometry(win);
    }

    const windows = workspace.windowList();
    for (let i = 0; i < windows.length; i++) {
        attach(windows[i]);
    }
    workspace.windowAdded.connect(attach);
})();
