package com.github.asl.foundation.uds

/** Peer process credentials obtained via `SO_PEERCRED` on a connected [UnixSocket]. */
data class UnixPeerCredentials(val pid: Int, val uid: Int, val gid: Int)
