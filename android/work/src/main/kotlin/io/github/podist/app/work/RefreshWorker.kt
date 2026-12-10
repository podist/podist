// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.work

import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.os.Build
import android.os.Environment
import android.os.StatFs
import androidx.core.app.NotificationCompat
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import io.github.podist.app.core.AppException
import io.github.podist.app.playback.PodistCore
import java.util.concurrent.TimeUnit

private const val WORK_NAME = "refresh"
private const val CHANNEL = "downloads"
private const val NOTIFICATION_ID = 2

/**
 * The periodic refresh (04): every 6 hours on a connected network, refresh every podcast,
 * then download what the smart download plan wants (Rust decides what; this decides when).
 */
class RefreshWorker(
    context: Context,
    params: WorkerParameters,
) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val podist = applicationContext as? PodistCore ?: return Result.failure()
        if (!podist.ready) return Result.failure()
        val core = podist.core
        return try {
            core.refreshAll()
            // Downloads can take long: a foreground data transfer (04). Not allowed from the
            // background on some versions: then a plain worker, resumed next time.
            try {
                setForeground(foregroundInfo())
            } catch (e: IllegalStateException) {
                // Carry on without it.
            }
            core.runDownloadPlan(freeBytes(), metered())
            Result.success()
        } catch (e: AppException) {
            Result.retry()
        }
    }

    override suspend fun getForegroundInfo(): ForegroundInfo = foregroundInfo()

    private fun foregroundInfo(): ForegroundInfo {
        val manager = applicationContext.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL, applicationContext.getString(R.string.downloads_channel), NotificationManager.IMPORTANCE_LOW),
        )
        val notification =
            NotificationCompat
                .Builder(applicationContext, CHANNEL)
                .setSmallIcon(android.R.drawable.stat_sys_download)
                .setContentTitle(applicationContext.getString(R.string.downloads_running))
                .setOngoing(true)
                .build()
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ForegroundInfo(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        } else {
            ForegroundInfo(NOTIFICATION_ID, notification)
        }
    }

    /** Free space where episodes are downloaded (the plan keeps 1 GB of it free). */
    private fun freeBytes(): ULong {
        val dir = applicationContext.getExternalFilesDir(Environment.DIRECTORY_PODCASTS) ?: applicationContext.filesDir
        return StatFs(dir.path).availableBytes.coerceAtLeast(0).toULong()
    }

    /** Whether the network is metered (mobile data): then only the next episode, if allowed. */
    private fun metered(): Boolean = applicationContext.getSystemService(ConnectivityManager::class.java)?.isActiveNetworkMetered ?: true

    companion object {
        /** Schedules the periodic refresh once (an existing schedule stays). */
        fun schedule(context: Context) {
            val constraints =
                Constraints
                    .Builder()
                    .setRequiredNetworkType(NetworkType.CONNECTED)
                    .setRequiresBatteryNotLow(true)
                    .setRequiresStorageNotLow(true)
                    .build()
            val request =
                PeriodicWorkRequestBuilder<RefreshWorker>(6, TimeUnit.HOURS)
                    .setConstraints(constraints)
                    .build()
            WorkManager
                .getInstance(context)
                .enqueueUniquePeriodicWork(WORK_NAME, ExistingPeriodicWorkPolicy.KEEP, request)
        }
    }
}
