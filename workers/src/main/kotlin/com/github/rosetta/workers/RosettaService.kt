/* Android Service 进程基座:FGS 装配(仅 supervisor 使用)。 */
package com.github.rosetta.workers

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service

abstract class RosettaService : Service() {

    /** FGS 装配(内联 + 固定 label;通知合并同组)。 */
    protected fun startFgs(label: String, id: Int) {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, "rosetta 会话",
                NotificationManager.IMPORTANCE_LOW))
        startForeground(id, Notification.Builder(this, CHANNEL)
            .setContentTitle("rosetta 会话运行中")
            .setContentText(label)
            .setGroup(GROUP)
            .setSmallIcon(android.R.drawable.stat_notify_more)
            .build())
    }

    companion object {
        private const val CHANNEL = "rosetta.session"
        private const val GROUP = "rosetta.session.group"
    }
}
