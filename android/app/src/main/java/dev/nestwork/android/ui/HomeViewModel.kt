package dev.nestwork.android.ui

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.nestwork.android.core.Lane
import dev.nestwork.android.core.Pins
import dev.nestwork.android.core.Ray
import dev.nestwork.android.core.RayFailure
import dev.nestwork.android.core.toSnapshot
import dev.nestwork.android.vpn.Phase
import dev.nestwork.android.vpn.Tunnel
import dev.nestwork.android.vpn.TunnelStatus
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flatMapLatest
import kotlinx.coroutines.flow.flowOf
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch

sealed interface CheckUi {
    data object Running : CheckUi
    data class Answered(val millis: Long) : CheckUi
    data object NoAnswer : CheckUi
}

sealed interface JoinUi {
    data object Idle : JoinUi
    data object Joining : JoinUi
    /** Asked to join [network]; a coordinator must accept this phone first. */
    data class Pending(val network: String) : JoinUi
    data class Error(val message: String) : JoinUi
}

class HomeViewModel(private val app: Application) : AndroidViewModel(app) {
    private val retries = MutableSharedFlow<Unit>(extraBufferCapacity = 1)

    val tunnel: StateFlow<TunnelStatus> = Tunnel.status

    private val pins = Pins.get(app)
    private val _query = MutableStateFlow("")
    val query: StateFlow<String> = _query.asStateFlow()

    /** Rayfish's answers; read only while connected and the screen shows. */
    @OptIn(ExperimentalCoroutinesApi::class)
    private val feed = Tunnel.status
        .map { it.phase == Phase.Connected }
        .distinctUntilChanged()
        .flatMapLatest { up ->
            if (!up) {
                flowOf(Feed.Starting)
            } else {
                feedFlow(
                    // A no-op once the VPN service has started the node.
                    start = { Ray.call(app, Ray.START_TIMEOUT_MS) { it.start() } },
                    status = { Ray.call(app) { it.status() }.toSnapshot() },
                    retry = retries,
                    describe = ::describe,
                    pollMs = POLL_MS,
                )
            }
        }

    val state: StateFlow<HomeState> = combine(feed, pins.ids, _query) { f, p, q -> homeState(f, p, q) }
        .stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), HomeState.Starting)

    fun setQuery(q: String) {
        _query.value = q
    }

    fun togglePin(nodeId: String) = pins.toggle(nodeId)

    private val _check = MutableStateFlow<Map<String, CheckUi>>(emptyMap())

    /** Results of "Check connection", by endpoint id. */
    val checks: StateFlow<Map<String, CheckUi>> = _check.asStateFlow()

    /** Dials the device (Rayfish `wake_peer`) and times the answer. */
    fun check(nodeId: String) {
        if (_check.value[nodeId] == CheckUi.Running) return
        _check.update { it + (nodeId to CheckUi.Running) }
        viewModelScope.launch {
            val started = System.nanoTime()
            val result = try {
                val ok = Ray.call(app, Ray.WAKE_TIMEOUT_MS, Lane.Network) { it.wakePeer(nodeId) }
                if (ok) CheckUi.Answered((System.nanoTime() - started) / 1_000_000) else CheckUi.NoAnswer
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                CheckUi.NoAnswer
            } catch (e: LinkageError) {
                CheckUi.NoAnswer
            }
            _check.update { it + (nodeId to result) }
        }
    }

    private val _join = MutableStateFlow<JoinUi>(JoinUi.Idle)
    val join: StateFlow<JoinUi> = _join.asStateFlow()

    fun retry() {
        retries.tryEmit(Unit)
    }

    /** Joins with an invite code. The code is never logged or kept. */
    fun join(code: String) {
        val c = code.trim()
        if (c.isEmpty() || _join.value == JoinUi.Joining) return
        _join.value = JoinUi.Joining
        viewModelScope.launch {
            _join.value = try {
                val info = Ray.call(app, Ray.JOIN_TIMEOUT_MS, Lane.Network) { it.join(c) }
                if (info.pending) JoinUi.Pending(cleanName(info.name)) else JoinUi.Idle
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                JoinUi.Error(describe(e))
            } catch (e: LinkageError) {
                JoinUi.Error(describe(e))
            }
        }
    }

    fun vpnConsentDenied() {
        Tunnel.set(TunnelStatus(Phase.Disconnected, "Nestwork needs your OK to set up a VPN before it can connect."))
    }

    private companion object {
        const val POLL_MS = 3_000L

        fun describe(e: Throwable): String = when (e) {
            is RayFailure -> e.message ?: "Rayfish failed."
            is UnsatisfiedLinkError -> "This build is missing its network library."
            else -> "Something went wrong (${e.javaClass.simpleName})."
        }
    }
}
