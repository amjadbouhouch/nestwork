package dev.nestwork.android.vpn

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import dev.nestwork.android.MainActivity
import dev.nestwork.android.R

/** The one status notification: ongoing while connected, dismissable when not. */
object Notifications {
    const val ID = 1
    private const val CHANNEL = "connection"

    fun ensureChannel(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        if (nm.getNotificationChannel(CHANNEL) == null) {
            nm.createNotificationChannel(
                NotificationChannel(CHANNEL, "Connection", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "Whether this phone is connected to your devices"
                    setShowBadge(false)
                },
            )
        }
    }

    fun build(context: Context, phase: Phase): Notification {
        ensureChannel(context)
        val open = PendingIntent.getActivity(
            context, 0,
            Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val b = Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat_nestwork)
            .setContentTitle(phaseLabel(phase))
            .setContentIntent(open)
            .setShowWhen(false)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setOngoing(phase != Phase.Disconnected)
        when (phase) {
            Phase.Connected -> b.addAction(
                Notification.Action.Builder(null, "Disconnect", serviceIntent(context, NestVpnService.ACTION_DISCONNECT)).build(),
            )
            Phase.Disconnected -> b.addAction(
                Notification.Action.Builder(null, "Connect", serviceIntent(context, NestVpnService.ACTION_CONNECT)).build(),
            )
            else -> Unit
        }
        return b.build()
    }

    /** Shown after a disconnect, like Tailscale's: one tap reconnects; swipe it away to hide it. */
    fun showDisconnected(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        if (nm.areNotificationsEnabled()) nm.notify(ID, build(context, Phase.Disconnected))
    }

    private fun serviceIntent(context: Context, action: String): PendingIntent {
        val intent = Intent(context, NestVpnService::class.java).setAction(action)
        return if (action == NestVpnService.ACTION_CONNECT) {
            PendingIntent.getForegroundService(context, 1, intent, PendingIntent.FLAG_IMMUTABLE)
        } else {
            PendingIntent.getService(context, 2, intent, PendingIntent.FLAG_IMMUTABLE)
        }
    }
}
