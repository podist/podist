// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.work

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.StatFs
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import io.github.podist.app.core.AppException
import io.github.podist.app.playback.PodistCore

private const val WORK_NAME = "downloads"

/**
 * Automatic downloads (04), one episode per run so each run stays short and resumable
 * (Android stops long background work; a stopped run is tried again and the `.part`
 * resumes). While the plan wants more, the next run is queued.
 */
class DownloadWorker(
    context: Context,
    params: WorkerParameters,
) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val podist = applicationContext as? PodistCore ?: return Result.failure()
        if (!podist.ready) return Result.failure()
        // A foreground data transfer where Android allows it (04); a plain worker otherwise.
        try {
            setForeground(foregroundInfo())
        } catch (e: IllegalStateException) {
            // Carry on without it: one episode per run.
        }
        return try {
            val result = podist.core.runDownloadPlan(freeBytes(podist), network.isMetered(applicationContext), 1u)
            if (result.remaining > 0u) next(applicationContext)
            Result.success()
        } catch (e: AppException) {
            Result.retry()
        }
    }

    override suspend fun getForegroundInfo(): ForegroundInfo = foregroundInfo()

    private fun foregroundInfo(): ForegroundInfo = downloadForegroundInfo(applicationContext)

    companion object {
        private val constraints =
            Constraints
                .Builder()
                .setRequiredNetworkType(NetworkType.CONNECTED)
                .setRequiresBatteryNotLow(true)
                .setRequiresStorageNotLow(true)
                .build()

        /** Starts the downloads unless they're already running or queued. */
        fun start(context: Context) = enqueue(context, ExistingWorkPolicy.KEEP)

        /** The next run, after this one (from inside a run). */
        private fun next(context: Context) = enqueue(context, ExistingWorkPolicy.APPEND_OR_REPLACE)

        private fun enqueue(
            context: Context,
            policy: ExistingWorkPolicy,
        ) {
            val request =
                OneTimeWorkRequestBuilder<DownloadWorker>()
                    .setConstraints(constraints)
                    .build()
            WorkManager.getInstance(context).enqueueUniqueWork(WORK_NAME, policy, request)
        }
    }
}

/** Free space where episodes are downloaded (the plan keeps 1 GB of it free). */
fun freeBytes(podist: PodistCore): ULong = StatFs(podist.downloadDir.apply { mkdirs() }.path).availableBytes.coerceAtLeast(0).toULong()

/**
 * Whether this work's network is metered (mobile data: only the next episode, 04). The
 * work's own network, not the system default, which may differ mid-switch or with a VPN.
 */
internal fun Network?.isMetered(context: Context): Boolean {
    val manager = context.getSystemService(ConnectivityManager::class.java) ?: return true
    val network = this ?: manager.activeNetwork ?: return true
    val capabilities = manager.getNetworkCapabilities(network) ?: return true
    return !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
}

/**
 * Whether the device's network now is metered, or null with no network: the download
 * status's view (D91).
 */
fun Context.meteredNow(): Boolean? {
    val network = getSystemService(ConnectivityManager::class.java)?.activeNetwork ?: return null
    return network.isMetered(this)
}
