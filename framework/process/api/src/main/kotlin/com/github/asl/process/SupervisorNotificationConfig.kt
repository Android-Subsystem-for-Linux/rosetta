package com.github.asl.process

/**
 * Host-app notification metadata for `SupervisorService`'s foreground notification, loaded lazily
 * via `ApkServiceLoader` (Java `ServiceLoader`).
 *
 * Applications may register a single public no-arg implementation (for example with
 * `@AutoService(SupervisorNotificationConfig::class)`). When no implementation is registered,
 * `SupervisorService` falls back to generic library defaults.
 */
interface SupervisorNotificationConfig {
    val channelName: String
    val channelDescription: String
    val notificationTitle: String
    val notificationText: String
    val smallIconRes: Int
    val accentColorArgb: Int?
}
