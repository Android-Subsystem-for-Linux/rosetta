package com.github.rosetta.sys.display;

import com.github.rosetta.sys.display.DisplayState;

interface IDisplayListener {
    oneway void onStateChanged(in DisplayState state);
    oneway void onClipboardChanged(String mimeType, in byte[] data);
    oneway void onManualImeToggle(boolean show);
}
