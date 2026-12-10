// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.work

import android.app.job.JobInfo
import android.app.job.JobScheduler
import android.content.ComponentName
import android.content.Context
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.PersistableBundle
import androidx.annotation.RequiresApi
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingWorkPolicy
import androidx.work.ForegroundInfo
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.OutOfQuotaPolicy
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import io.github.podist.app.core.AppException
import io.github.podist.app.playback.PodistCore
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

internal const val EPISODE = "episode"
private const val NAMESPACE = "user-downloads"

/**
 * Downloads the user tapped (04): they keep going when the app is closed. A user-initiated
 * data transfer job on API 34+, expedited work below. The UI watches [running] and
 * [failures] while it's open; the library has the outcome either way.
 */
object UserDownloads {
    private val runningNow = MutableStateFlow(emptySet<Long>())
    private val failed = MutableSharedFlow<Pair<Long, AppException>>(extraBufferCapacity = 16)

    /** Episodes asked for and not finished yet (in this process). */
    val running: StateFlow<Set<Long>> = runningNow.asStateFlow()

    /** A tapped download that failed, and why. */
    val failures: SharedFlow<Pair<Long, AppException>> = failed.asSharedFlow()

    /** Starts downloading [episode]; called while the app is visible (a user action). */
    fun start(
        context: Context,
        episode: Long,
    ) {
        if (episode in runningNow.value) return
        runningNow.update { it + episode }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startJob(context, episode)
        } else {
            val request =
                OneTimeWorkRequestBuilder<UserDownloadWorker>()
                    .setInputData(workDataOf(EPISODE to episode))
                    .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                    .setExpedited(OutOfQuotaPolicy.RUN_AS_NON_EXPEDITED_WORK_REQUEST)
                    .build()
            WorkManager.getInstance(context).enqueueUniqueWork("download-$episode", ExistingWorkPolicy.KEEP, request)
        }
    }

    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private fun startJob(
        context: Context,
        episode: Long,
    ) {
        val job =
            JobInfo
                .Builder(jobId(episode), ComponentName(context, UserDownloadJobService::class.java))
                .setUserInitiated(true)
                .setRequiredNetwork(NetworkRequest.Builder().addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).build())
                .setExtras(PersistableBundle().apply { putLong(EPISODE, episode) })
                .build()
        val scheduled = scheduler(context).schedule(job) == JobScheduler.RESULT_SUCCESS
        if (!scheduled) runningNow.update { it - episode }
    }

    /** Downloads [episode] (from the job or the worker); false if it failed. */
    internal suspend fun run(
        podist: PodistCore,
        episode: Long,
    ): Boolean =
        try {
            podist.core.downloadNow(episode)
            true
        } catch (e: AppException) {
            failed.tryEmit(episode to e)
            false
        } finally {
            runningNow.update { it - episode }
        }

    /** Our own job namespace, so ids can't collide with WorkManager's jobs. */
    @RequiresApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    internal fun scheduler(context: Context): JobScheduler = context.getSystemService(JobScheduler::class.java).forNamespace(NAMESPACE)

    private fun jobId(episode: Long): Int = (episode and Int.MAX_VALUE.toLong()).toInt()
}

/** A tapped download below API 34: expedited work (a foreground service below API 31). */
class UserDownloadWorker(
    context: Context,
    params: WorkerParameters,
) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val podist = applicationContext as? PodistCore ?: return Result.failure()
        val episode = inputData.getLong(EPISODE, -1)
        if (!podist.ready || episode < 0) return Result.failure()
        return if (UserDownloads.run(podist, episode)) Result.success() else Result.failure()
    }

    override suspend fun getForegroundInfo(): ForegroundInfo = downloadForegroundInfo(applicationContext)
}
