package com.github.asl.rosetta

import com.github.asl.foundation.os.ProcessContext
import com.github.asl.process.SupervisorNotificationConfig
import com.google.auto.service.AutoService

@AutoService(SupervisorNotificationConfig::class)
class RosettaSupervisorNotificationConfig : SupervisorNotificationConfig {
    override val channelName: String
        get() = ProcessContext.application.getString(
            R.string.rosetta_supervisor_notification_channel_name,
        )

    override val channelDescription: String
        get() = ProcessContext.application.getString(
            R.string.rosetta_supervisor_notification_channel_description,
        )

    override val notificationTitle: String
        get() = ProcessContext.application.getString(
            R.string.rosetta_supervisor_notification_title,
        )

    override val notificationText: String
        get() = ProcessContext.application.getString(
            R.string.rosetta_supervisor_notification_text,
        )

    override val smallIconRes: Int
        get() = R.drawable.ic_rosetta_notification_key

    override val accentColorArgb: Int
        get() = ProcessContext.application.getColor(R.color.rosetta_notification_color)
}
