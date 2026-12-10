package dev.nestwork.android.vpn

import android.app.PendingIntent
import android.content.Intent
import android.net.VpnService
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import dev.nestwork.android.MainActivity
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/** Quick settings tile. Exported only to SystemUI (BIND_QUICK_SETTINGS_TILE). */
class NestTileService : TileService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var watch: Job? = null

    override fun onStartListening() {
        watch = scope.launch { Tunnel.status.collect { render(it.phase) } }
    }

    override fun onStopListening() {
        watch?.cancel()
        watch = null
    }

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    override fun onClick() {
        when (Tunnel.status.value.phase) {
            Phase.Connected, Phase.Connecting -> NestVpnService.disconnect(this)
            Phase.Disconnecting -> Unit
            Phase.Disconnected ->
                if (VpnService.prepare(this) == null) {
                    NestVpnService.connect(this)
                } else {
                    // The VPN permission is asked in the app.
                    openApp(Intent(this, MainActivity::class.java).setAction(MainActivity.ACTION_CONNECT))
                }
        }
    }

    private fun openApp(intent: Intent) {
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE))
        } else {
            @Suppress("DEPRECATION", "StartActivityAndCollapseDeprecated")
            startActivityAndCollapse(intent)
        }
    }

    private fun render(phase: Phase) {
        val tile = qsTile ?: return
        tile.state = when (phase) {
            Phase.Connected, Phase.Connecting -> Tile.STATE_ACTIVE
            else -> Tile.STATE_INACTIVE
        }
        tile.label = "Nestwork"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) tile.subtitle = phaseLabel(phase)
        tile.updateTile()
    }
}
