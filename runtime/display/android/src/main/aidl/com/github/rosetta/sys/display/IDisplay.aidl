package com.github.rosetta.sys.display;

import android.view.Surface;
import com.github.rosetta.sys.display.DisplayState;
import com.github.rosetta.sys.display.IDisplayListener;

interface IDisplay {
    String socketDirectory();
    DisplayState state();
    void attachSurface(in Surface surface, int width, int height, int refreshMhz, float scale, int physWidthMm, int physHeightMm, long generation);
    void detachSurface(long generation);
    oneway void updateScale(float scale);
    oneway void updateDisplayMetrics(int refreshMhz, int physWidthMm, int physHeightMm);
    oneway void setViewport(float zoom, float panX, float panY);
    oneway void sendInputEvents(in byte[] events);
    oneway void setClipboard(String mimeType, in byte[] data);
    oneway void sendImeCommit(String preeditText, String commitText, boolean clearPreedit, int deleteBefore, int deleteAfter);
    void registerListener(IDisplayListener listener);
    void unregisterListener(IDisplayListener listener);
}
