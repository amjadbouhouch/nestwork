package dev.nestwork.android.vpn

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

enum class Phase {
    Disconnected, Connecting, Connected, Disconnecting;

    /** The switch and the tile show "on". */
    val isOn: Boolean get() = this == Connecting || this == Connected
}

/** [error] is the reason the last connect failed, shown until the next connect. */
data class TunnelStatus(val phase: Phase, val error: String? = null)

/** The tunnel's state for the UI, the tile and the notification. Written only by [NestVpnService]. */
object Tunnel {
    private val _status = MutableStateFlow(TunnelStatus(Phase.Disconnected))
    val status: StateFlow<TunnelStatus> = _status.asStateFlow()

    fun set(status: TunnelStatus) {
        _status.value = status
    }
}

/** The words the switch, the tile and the notification use. */
fun phaseLabel(phase: Phase): String = when (phase) {
    Phase.Disconnected -> "Not connected"
    Phase.Connecting -> "Connecting…"
    Phase.Connected -> "Connected"
    Phase.Disconnecting -> "Disconnecting…"
}
