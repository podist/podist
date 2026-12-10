// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.work

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.pm.ServiceInfo
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.work.ForegroundInfo

private const val CHANNEL = "downloads"

/** The id of the automatic downloads' notification (the playback notification is 1). */
internal const val DOWNLOAD_NOTIFICATION_ID = 2

/** Tapped downloads' notification: its own, so one ending doesn't remove the other's. */
internal const val USER_DOWNLOAD_NOTIFICATION_ID = 3

/** The ongoing notification shown while episodes download (automatic or tapped). */
internal fun downloadNotification(context: Context): Notification {
    context.getSystemService(NotificationManager::class.java).createNotificationChannel(
        NotificationChannel(CHANNEL, context.getString(R.string.downloads_channel), NotificationManager.IMPORTANCE_LOW),
    )
    return NotificationCompat
        .Builder(context, CHANNEL)
        .setSmallIcon(android.R.drawable.stat_sys_download)
        .setContentTitle(context.getString(R.string.downloads_running))
        .setOngoing(true)
        .build()
}

/** [downloadNotification] for a foreground worker (a data transfer). */
internal fun downloadForegroundInfo(
    context: Context,
    id: Int = DOWNLOAD_NOTIFICATION_ID,
): ForegroundInfo {
    val notification = downloadNotification(context)
    return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        ForegroundInfo(id, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
    } else {
        ForegroundInfo(id, notification)
    }
}
