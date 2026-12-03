package com.github.rosetta.displaysys;

import android.view.Surface;
import com.github.rosetta.displaysys.DisplayState;
import com.github.rosetta.displaysys.IDisplayListener;

interface IDisplay {
    String socketDirectory();
    DisplayState state();
    void attachSurface(in Surface surface, int width, int height, int refreshMhz, float scale, long generation);
    void detachSurface(long generation);
    oneway void updateScale(float scale);
    oneway void setViewport(float zoom, float panX, float panY);
    oneway void sendInputEvents(in byte[] events);
    oneway void setClipboard(String mimeType, in byte[] data);
    oneway void sendImeCommit(String preeditText, String commitText, boolean clearPreedit, int deleteBefore, int deleteAfter);
    void registerListener(IDisplayListener listener);
    void unregisterListener(IDisplayListener listener);
}
