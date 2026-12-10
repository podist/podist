// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app.work

import android.annotation.SuppressLint
import android.app.job.JobParameters
import android.app.job.JobService
import android.os.Build
import io.github.podist.app.playback.PodistCore
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/**
 * A tapped download on API 34+: a user-initiated data transfer job (04). It runs until the
 * episode is downloaded; if the system stops it, it's rescheduled and the `.part` resumes.
 * Its jobs have their own namespace ([UserDownloads.scheduler]), apart from WorkManager's ids.
 */
@SuppressLint("SpecifyJobSchedulerIdRange")
class UserDownloadJobService : JobService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main)
    private val jobs = mutableMapOf<Int, Job>()

    override fun onStartJob(params: JobParameters): Boolean {
        val podist = application as? PodistCore
        val episode = params.extras.getLong(EPISODE, -1)
        // Only scheduled on API 34+ (UserDownloads.start).
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return false
        if (podist == null || !podist.ready || episode < 0) return false
        setNotification(params, USER_DOWNLOAD_NOTIFICATION_ID, downloadNotification(this), JOB_END_NOTIFICATION_POLICY_REMOVE)
        jobs[params.jobId] =
            scope.launch {
                UserDownloads.run(podist, episode)
                jobs.remove(params.jobId)
                jobFinished(params, false)
            }
        return true
    }

    override fun onStopJob(params: JobParameters): Boolean {
        jobs.remove(params.jobId)?.cancel()
        // Stopped by the user from the task manager: don't come back. Otherwise resume later.
        return Build.VERSION.SDK_INT < Build.VERSION_CODES.S || params.stopReason != JobParameters.STOP_REASON_USER
    }

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }
}
