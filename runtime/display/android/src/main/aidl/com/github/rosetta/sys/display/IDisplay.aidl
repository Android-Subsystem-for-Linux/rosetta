package com.github.rosetta.sys.display;

import android.view.Surface;
import com.github.rosetta.sys.display.DisplayState;
import com.github.rosetta.sys.display.IDisplayListener;
import com.github.rosetta.worker.parcel.ParcelCancellableContinuation;
import com.github.rosetta.worker.parcel.ParcelUnit;

@JavaPassthrough(annotation="@com.github.rosetta.worker.annotations.AsyncBinder")
interface IDisplay {
    String socketDirectory();
    DisplayState state();
    oneway void attachSurface(
        in Surface surface,
        int width,
        int height,
        int refreshMhz,
        float scale,
        int physWidthMm,
        int physHeightMm,
        long generation,
        in ParcelCancellableContinuation<ParcelUnit> cont
    );
    oneway void detachSurface(long generation, in ParcelCancellableContinuation<ParcelUnit> cont);
    oneway void updateScale(float scale);
    oneway void updateDisplayMetrics(int refreshMhz, int physWidthMm, int physHeightMm);
    oneway void setViewport(float zoom, float panX, float panY);
    oneway void sendInputEvents(in byte[] events);
    oneway void setClipboard(String mimeType, in byte[] data);
    oneway void sendImeCommit(String preeditText, String commitText, boolean clearPreedit, int deleteBefore, int deleteAfter);
    void registerListener(IDisplayListener listener);
    void unregisterListener(IDisplayListener listener);
}
