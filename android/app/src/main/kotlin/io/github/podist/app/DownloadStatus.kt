// SPDX-License-Identifier: GPL-3.0-or-later
package io.github.podist.app

import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Handler
import android.os.Looper
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import io.github.podist.app.core.App
import io.github.podist.app.core.AppException
import io.github.podist.app.core.DownloadStatus
import io.github.podist.app.core.StatusEpisode
import io.github.podist.app.core.StatusReason
import io.github.podist.app.playback.PodistCore
import io.github.podist.app.work.freeBytes
import io.github.podist.app.work.meteredNow
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Settings › downloads › download status (D91): worked out when opened, from the plan as it
 * stands (free space and network now), and again when the network comes or goes: what's downloaded and why, what will download next,
 * and what's wanted but waiting, and why. Nothing downloads from here.
 */
@Composable
fun DownloadStatusScreen(
    core: App,
    model: LibraryModel,
) {
    val context = LocalContext.current.applicationContext
    var failure by remember { mutableStateOf<Notice.Failed?>(null) }
    var offline by remember { mutableStateOf(false) }
    // The network coming or going changes the plan (offline, mobile data): worked out again
    // when that changes (not on every signal-strength update).
    var network by remember { mutableStateOf(context.meteredNow()) }
    val manager = remember(context) { context.getSystemService(ConnectivityManager::class.java) }
    DisposableEffect(manager) {
        // The default network the state describes: a late loss of an older one changes nothing.
        var current: Network? = null
        val callback =
            // From what the callback says: asking again may still see the network just lost.
            object : ConnectivityManager.NetworkCallback() {
                override fun onLost(n: Network) {
                    if (n == current) network = null
                }

                // Also follows every new default network.
                override fun onCapabilitiesChanged(
                    n: Network,
                    capabilities: NetworkCapabilities,
                ) {
                    current = n
                    network = !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                }
            }
        // On the main thread, like every other state write here.
        manager?.registerDefaultNetworkCallback(callback, Handler(Looper.getMainLooper()))
        onDispose { manager?.unregisterNetworkCallback(callback) }
    }
    // Again after every load (a refresh), when a download starts, ends or is deleted, and
    // when the network changes.
    val status by produceState<DownloadStatus?>(null, core, model.loads, model.downloadsChanged, network) {
        value =
            try {
                val free = withContext(Dispatchers.IO) { freeBytes(context as PodistCore) }
                // Without the system's network service there are no callbacks: ask each time.
                val metered = if (manager == null) context.meteredNow() else network
                // Offline: the plan as on wi-fi, under a line saying nothing downloads now.
                offline = metered == null
                core.downloadStatus(free, metered ?: false).also { failure = null }
            } catch (e: AppException) {
                failure = Notice.Failed(e.failure(), e.message.orEmpty())
                null
            }
    }
    LazyColumn(
        Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = Space.margin, end = Space.margin, top = 20.dp, bottom = 20.dp),
    ) {
        item(key = "title") { BasicText(stringResource(R.string.status_title), style = Type.title) }
        failure?.let { f ->
            item(key = "failure") {
                Spacer(Modifier.height(Space.rowGap))
                BasicText(failureText(f.failure, f.detail), style = Type.item)
            }
        }
        if (offline) {
            item(key = "offline") {
                Spacer(Modifier.height(Space.rowGap))
                BasicText(stringResource(R.string.status_offline), style = Type.body.copy(color = Palette.secondary))
            }
        }
        val s = status ?: return@LazyColumn
        val sections =
            listOf(
                Triple("downloaded", R.string.status_downloaded, s.downloaded),
                Triple("next", R.string.status_to_download, s.toDownload),
                Triple("waiting", R.string.status_waiting, s.waiting),
            )
        for ((key, title, list) in sections) {
            item(key = key) {
                Spacer(Modifier.height(Space.sectionGap))
                BasicText(stringResource(title, list.size), style = Type.item.copy(color = accent))
                if (key == "downloaded") {
                    val used = sizeText(s.usedBytes)
                    val line =
                        if (s.capBytes == ULong.MAX_VALUE) {
                            stringResource(R.string.status_used_no_limit, used)
                        } else {
                            stringResource(R.string.status_used, used, capText(s.capBytes))
                        }
                    BasicText(line, style = Type.meta)
                }
                if (list.isEmpty()) {
                    BasicText(stringResource(R.string.status_none), style = Type.meta, modifier = Modifier.padding(vertical = 8.dp))
                }
            }
            items(list, key = { "$key:${it.id}" }) { StatusRow(it) }
        }
    }
}

@Composable
private fun StatusRow(e: StatusEpisode) {
    Column(Modifier.fillMaxWidth().padding(vertical = 8.dp)) {
        BasicText(
            e.title.ifBlank { stringResource(R.string.podcast_untitled) },
            style = Type.item,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        BasicText(
            listOf(
                e.podcastTitle,
                stringResource(reasonText(e.reason)),
                if (e.downloading) stringResource(R.string.status_downloading) else "",
            ).filter { it.isNotEmpty() }
                .joinToString(stringResource(R.string.list_separator)),
            style = Type.meta,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

private fun reasonText(reason: StatusReason): Int =
    when (reason) {
        StatusReason.NEXT -> R.string.status_reason_next
        StatusReason.IN_PROGRESS -> R.string.status_reason_in_progress
        StatusReason.UPCOMING -> R.string.status_reason_upcoming
        StatusReason.PLAYING -> R.string.status_reason_playing
        StatusReason.KEPT -> R.string.status_reason_kept
        StatusReason.PLAYED -> R.string.status_reason_played
        StatusReason.OTHER -> R.string.status_reason_other
        StatusReason.ASKED -> R.string.status_reason_asked
        StatusReason.OVER_BUDGET -> R.string.status_reason_over_budget
        StatusReason.METERED -> R.string.status_reason_metered
        StatusReason.FAILED_RECENTLY -> R.string.status_reason_failed
    }
