// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.work

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import io.github.podist.app.core.NewEpisodeNotice

private const val CHANNEL = "new_episodes"

/** Its own id: 2 and 3 are the downloads' (DownloadNotification.kt). */
private const val NOTIFICATION_ID = 4

/** An activity intent extra: open the app on the `new` page (from this notification). */
const val EXTRA_OPEN_NEW = "io.github.podist.app.OPEN_NEW"

/**
 * The new-episode notification (D85): one summary of what a background refresh found
 * ("4 new episodes", the podcasts named); a tap opens the `new` page. Nothing without the
 * permission to notify (API 33+).
 */
fun postNewEpisodes(
    context: Context,
    notice: NewEpisodeNotice,
) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
        ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
        PackageManager.PERMISSION_GRANTED
    ) {
        return
    }
    val manager = context.getSystemService(NotificationManager::class.java) ?: return
    manager.createNotificationChannel(
        NotificationChannel(CHANNEL, context.getString(R.string.new_episodes_channel), NotificationManager.IMPORTANCE_DEFAULT),
    )
    val open =
        context.packageManager.getLaunchIntentForPackage(context.packageName)?.let { launch ->
            launch
                .putExtra(EXTRA_OPEN_NEW, true)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            PendingIntent.getActivity(context, 1, launch, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        }
    val count = notice.count.toInt()
    val names = notice.podcasts.joinToString(context.getString(R.string.new_episodes_separator))
    val notification =
        NotificationCompat
            .Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_notify_new)
            .setContentTitle(context.resources.getQuantityString(R.plurals.new_episodes_title, count, count))
            .setContentText(names)
            .setStyle(NotificationCompat.BigTextStyle().bigText(names))
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
    manager.notify(NOTIFICATION_ID, notification)
}
