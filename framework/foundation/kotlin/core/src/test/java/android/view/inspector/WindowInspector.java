package android.view.inspector;

import android.view.View;
import java.util.Collections;
import java.util.List;

/** Pure-JVM test stub supplying an empty window list for ProcessContext resolution. */
public final class WindowInspector {
    private WindowInspector() {}

    public static List<View> getGlobalWindowViews() {
        return Collections.emptyList();
    }
}
