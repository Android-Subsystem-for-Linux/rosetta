package com.github.rosetta.displaysys;

import com.github.rosetta.displaysys.DisplayState;

interface IDisplayListener {
    oneway void onStateChanged(in DisplayState state);
    oneway void onClipboardChanged(String mimeType, in byte[] data);
    oneway void onPointerLockChanged(boolean locked);
    oneway void onImeStateChanged(boolean active, int cursorX, int cursorY, int cursorWidth, int cursorHeight);
}
