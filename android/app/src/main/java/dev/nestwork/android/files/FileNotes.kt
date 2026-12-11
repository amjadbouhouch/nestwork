package dev.nestwork.android.files

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.SystemClock
import dev.nestwork.android.MainActivity
import dev.nestwork.android.R
import dev.nestwork.android.vpn.NestVpnService

/**
 * File notifications. Two channels: "Transfers" (low: progress, no sound) and "Files"
 * (default: a file arrived, an offer waits for the user, a transfer failed). Every action goes
 * to the non-exported VPN service. Names shown are cleaned peer text, never run.
 */
class FileNotes(private val context: Context) {
    private val nm = context.getSystemService(NotificationManager::class.java)

    /** Transfer id -> what its notification shows, to redraw it at most once a second. */
    private val shown = HashMap<Long, Shown>()

    private data class Shown(val percent: Int, val phase: TransferPhase, val atMs: Long)
    private val offers = HashSet<Long>()

    init {
        if (nm.getNotificationChannel(CH_PROGRESS) == null) {
            nm.createNotificationChannel(
                NotificationChannel(CH_PROGRESS, "Transfers", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "Files being sent or received"
                    setShowBadge(false)
                },
            )
        }
        if (nm.getNotificationChannel(CH_FILES) == null) {
            nm.createNotificationChannel(
                NotificationChannel(CH_FILES, "Files", NotificationManager.IMPORTANCE_DEFAULT).apply {
                    description = "Files received, and files waiting for your OK"
                },
            )
        }
    }

    private fun enabled() = nm.areNotificationsEnabled()

    /** Shows progress for moving transfers; clears those that ended or left the list. */
    fun transfers(rows: List<TransferRow>) {
        val live = rows.filter { it.phase == TransferPhase.Offered || it.phase == TransferPhase.Transferring }
        val liveIds = live.map { it.id }.toSet()
        for (id in shown.keys - liveIds) nm.cancel(TAG_PROGRESS, key(id))
        shown.keys.retainAll(liveIds)
        if (!enabled()) return
        val now = SystemClock.elapsedRealtime()
        for (r in live) {
            val pct = percent(r.transferred, r.size)
            val last = shown[r.id]
            if (last != null && last.phase == r.phase && (last.percent == pct || now - last.atMs < 1_000)) continue
            shown[r.id] = Shown(pct, r.phase, now)
            val title = when {
                r.outgoing && r.phase == TransferPhase.Offered -> "Waiting for ${r.peer} to take ${r.name}"
                r.outgoing -> "Sending ${r.name} to ${r.peer}"
                else -> "Receiving ${r.name} from ${r.peer}"
            }
            val b = Notification.Builder(context, CH_PROGRESS)
                .setSmallIcon(R.drawable.ic_stat_nestwork)
                .setContentTitle(title)
                .setContentText("${formatSize(r.transferred)} of ${formatSize(r.size)}")
                .setProgress(100, pct, r.phase == TransferPhase.Offered)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setShowWhen(false)
                .setContentIntent(openApp())
                .addAction(Notification.Action.Builder(null, "Cancel", service(NestVpnService.ACTION_CANCEL_TRANSFER, r.id)).build())
            nm.notify(TAG_PROGRESS, key(r.id), b.build())
        }
    }

    /** Offers that wait for the user: Accept / Decline. Clears the ones no longer waiting. */
    fun offers(waiting: List<WaitingOffer>, approval: Boolean) {
        val ask = waiting.filter { approval || it.reason != null && it.reason != ReceivePolicy.NOT_ENOUGH_SPACE && it.reason != ReceivePolicy.TOO_MANY }
        val ids = ask.map { it.id }.toSet()
        for (id in offers - ids) nm.cancel(TAG_OFFER, key(id))
        offers.retainAll(ids)
        if (!enabled()) return
        for (o in ask) {
            if (!offers.add(o.id)) continue
            val b = Notification.Builder(context, CH_FILES)
                .setSmallIcon(R.drawable.ic_stat_nestwork)
                .setContentTitle("${o.from} wants to send ${o.name}")
                .setContentText(o.reason?.let { "${formatSize(o.size)} · $it" } ?: formatSize(o.size))
                .setContentIntent(openApp())
                .setAutoCancel(false)
                .addAction(Notification.Action.Builder(null, "Accept", service(NestVpnService.ACTION_ACCEPT_OFFER, o.id)).build())
                .addAction(Notification.Action.Builder(null, "Decline", service(NestVpnService.ACTION_DECLINE_OFFER, o.id)).build())
            nm.notify(TAG_OFFER, key(o.id), b.build())
        }
    }

    fun received(file: ReceivedFile, offerId: Long) {
        if (!enabled()) return
        val open = PendingIntent.getActivity(
            context, key(offerId),
            FilesHub.openIntent(Uri.parse(file.uri), file.mime),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val b = Notification.Builder(context, CH_FILES)
            .setSmallIcon(R.drawable.ic_stat_nestwork)
            .setContentTitle("Received ${file.name}")
            .setContentText("From ${file.from} · ${formatSize(file.size)} · in Downloads/Nestwork")
            .setContentIntent(open)
            .setAutoCancel(true)
        nm.notify(TAG_DONE, key(offerId), b.build())
    }

    fun failed(title: String, reason: String, id: Long) {
        if (!enabled()) return
        val b = Notification.Builder(context, CH_FILES)
            .setSmallIcon(R.drawable.ic_stat_nestwork)
            .setContentTitle(title)
            .setContentText(reason)
            .setContentIntent(openApp())
            .setAutoCancel(true)
        nm.notify(TAG_DONE, key(id), b.build())
    }

    /** Disconnected: nothing moves and nothing can be accepted any more. */
    fun clearLive() {
        for (id in shown.keys) nm.cancel(TAG_PROGRESS, key(id))
        for (id in offers) nm.cancel(TAG_OFFER, key(id))
        shown.clear()
        offers.clear()
    }

    private fun openApp() = PendingIntent.getActivity(
        context, 0,
        Intent(context, MainActivity::class.java).setAction(MainActivity.ACTION_FILES).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /** A service action for one id; the data uri keeps each id's PendingIntent apart. */
    private fun service(action: String, id: Long): PendingIntent = PendingIntent.getService(
        context, key(id),
        Intent(context, NestVpnService::class.java).setAction(action)
            .setData(Uri.parse("nestwork://files/$action/$id"))
            .putExtra(NestVpnService.EXTRA_ID, id),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun key(id: Long): Int = (id xor (id ushr 32)).toInt() and 0x7fffffff

    private companion object {
        const val CH_PROGRESS = "transfers"
        const val CH_FILES = "files"
        const val TAG_PROGRESS = "transfer"
        const val TAG_OFFER = "offer"
        const val TAG_DONE = "file"
    }
}
