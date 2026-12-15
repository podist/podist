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
import android.os.Bundle
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import io.github.podist.app.core.NewEpisodeNotice

private const val CHANNEL = "new_episodes"

/** Its own id: 2 and 3 are the downloads' (DownloadNotification.kt). */
private const val NOTIFICATION_ID = 4

/** An activity intent extra: open the app on the `new` page (from this notification). */
const val EXTRA_OPEN_NEW = "io.github.podist.app.OPEN_NEW"

/** The notification's own record of what it announces, so a later notice adds to it. */
private const val EXTRA_COUNT = "io.github.podist.app.NEW_COUNT"
private const val EXTRA_PODCASTS = "io.github.podist.app.NEW_PODCASTS"

/**
 * Whether a notice can be shown now: notifications allowed for the app and the channel
 * (API 33+: the permission too). If not, the worker leaves the notice for later.
 */
fun canNotifyNewEpisodes(context: Context): Boolean {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
        ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
        PackageManager.PERMISSION_GRANTED
    ) {
        return false
    }
    val manager = NotificationManagerCompat.from(context)
    val channel = manager.getNotificationChannel(CHANNEL)
    return manager.areNotificationsEnabled() && channel?.importance != NotificationManager.IMPORTANCE_NONE
}

/** The app opened: what it announced is seen (the `new` page shows it). */
fun cancelNewEpisodes(context: Context) {
    NotificationManagerCompat.from(context).cancel(NOTIFICATION_ID)
}

/**
 * The new-episode notification (D85): one summary of what background refreshes found
 * ("4 new episodes", the podcasts named); a tap opens the `new` page. A notice while an
 * earlier one is still up adds to it.
 */
fun postNewEpisodes(
    context: Context,
    notice: NewEpisodeNotice,
) {
    if (!canNotifyNewEpisodes(context)) return
    val manager = context.getSystemService(NotificationManager::class.java) ?: return
    manager.createNotificationChannel(
        NotificationChannel(CHANNEL, context.getString(R.string.new_episodes_channel), NotificationManager.IMPORTANCE_DEFAULT),
    )
    val shown =
        manager.activeNotifications
            .firstOrNull { it.id == NOTIFICATION_ID }
            ?.notification
            ?.extras
    val count = notice.count.toInt() + (shown?.getInt(EXTRA_COUNT) ?: 0)
    // This notice's podcasts first, then the earlier ones not among them.
    val podcasts = (notice.podcasts + shown?.getStringArray(EXTRA_PODCASTS).orEmpty()).distinct()
    val open =
        context.packageManager.getLaunchIntentForPackage(context.packageName)?.let { launch ->
            launch
                .putExtra(EXTRA_OPEN_NEW, true)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
            PendingIntent.getActivity(context, 1, launch, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        }
    val names = podcasts.joinToString(context.getString(R.string.new_episodes_separator))
    val notification =
        NotificationCompat
            .Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_notify_new)
            .setContentTitle(context.resources.getQuantityString(R.plurals.new_episodes_title, count, count))
            .setContentText(names)
            .setStyle(NotificationCompat.BigTextStyle().bigText(names))
            .setContentIntent(open)
            .setAutoCancel(true)
            .addExtras(
                Bundle().apply {
                    putInt(EXTRA_COUNT, count)
                    putStringArray(EXTRA_PODCASTS, podcasts.toTypedArray())
                },
            ).build()
    manager.notify(NOTIFICATION_ID, notification)
}
