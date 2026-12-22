package com.github.asl.parcel.display

/** Whether the guest desktop can keep its shell and windows out of a host-reported safe area. */
enum class SafeAreaSupport {
    /** No guest session agent has reported yet. */
    UNKNOWN,

    /** The guest compositor reserves the safe area (e.g. `wlr-layer-shell` exclusive zones). */
    SUPPORTED,

    /** The guest compositor ignores the safe area, so content under cutouts stays hidden. */
    UNSUPPORTED,
}
