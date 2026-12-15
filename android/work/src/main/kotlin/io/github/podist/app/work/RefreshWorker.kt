// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.work

import android.content.Context
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import io.github.podist.app.core.AppException
import io.github.podist.app.playback.PodistCore
import java.util.concurrent.TimeUnit

private const val WORK_NAME = "refresh"

/**
 * The periodic refresh (04): every 6 hours on a connected network, refresh every podcast,
 * then, if the smart download plan wants anything, start the downloads (Rust decides what;
 * this decides when).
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
            // What it found, if new-episode notifications are on (D85; only here: the app
            // shows its "N new" when open). Blocked by Android: left for when they're allowed.
            if (canNotifyNewEpisodes(applicationContext)) {
                core.takeNewEpisodeNotice()?.let { postNewEpisodes(applicationContext, it) }
            }
            val metered = network.isMetered(applicationContext)
            if (core.plannedDownloads(freeBytes(podist), metered) > 0u) {
                DownloadWorker.start(applicationContext)
            }
            Result.success()
        } catch (e: AppException) {
            Result.retry()
        }
    }

    companion object {
        /** Schedules the periodic refresh (an existing schedule keeps its timing). */
        fun schedule(context: Context) {
            val request =
                PeriodicWorkRequestBuilder<RefreshWorker>(6, TimeUnit.HOURS)
                    .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                    .build()
            WorkManager
                .getInstance(context)
                // An existing schedule stays on its timing; an app update brings new constraints.
                .enqueueUniquePeriodicWork(WORK_NAME, ExistingPeriodicWorkPolicy.UPDATE, request)
        }
    }
}
