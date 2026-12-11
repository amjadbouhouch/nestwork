package dev.nestwork.android.ui

import android.app.Application
import android.net.Uri
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.nestwork.android.core.Pins
import dev.nestwork.android.core.Ray
import dev.nestwork.android.core.toSnapshot
import dev.nestwork.android.files.Sender
import dev.nestwork.android.files.ShareTarget
import dev.nestwork.android.files.SharedItem
import dev.nestwork.android.files.shareTargets
import dev.nestwork.android.vpn.Phase
import dev.nestwork.android.vpn.Tunnel
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

sealed interface Targets {
    data object Loading : Targets
    data class Failed(val message: String) : Targets
    data class Ready(val list: List<ShareTarget>) : Targets
}

sealed interface SendUi {
    data object Idle : SendUi
    data class Sending(val to: String, val done: Int, val total: Int) : SendUi
    /** [failed] files did not go; [reason] says why the first one did not. */
    data class Finished(val to: String, val sent: Int, val failed: Int, val reason: String?) : SendUi
}

/** The share sheet's screen: what was shared, where it can go, and the send. */
class ShareViewModel(private val app: Application) : AndroidViewModel(app) {
    private val _items = MutableStateFlow<List<SharedItem>?>(null)
    /** Null until read; empty when nothing shared is a file Nestwork may read. */
    val items: StateFlow<List<SharedItem>?> = _items.asStateFlow()

    private val _targets = MutableStateFlow<Targets>(Targets.Loading)
    val targets: StateFlow<Targets> = _targets.asStateFlow()

    private val _send = MutableStateFlow<SendUi>(SendUi.Idle)
    val send: StateFlow<SendUi> = _send.asStateFlow()

    val tunnel = Tunnel.status

    private var taken = false

    /** Reads the shared uris once (the first intent of this screen). */
    fun take(uris: List<Uri>) {
        if (taken) return
        taken = true
        viewModelScope.launch {
            _items.value = withContext(Dispatchers.IO) {
                Sender.clearLeftovers(app)
                Sender.describe(app, uris)
            }
        }
        viewModelScope.launch {
            Tunnel.status.map { it.phase == Phase.Connected }.distinctUntilChanged().collect { up ->
                if (up) loadTargets() else _targets.value = Targets.Loading
            }
        }
    }

    fun retry() {
        viewModelScope.launch { loadTargets() }
    }

    private suspend fun loadTargets() {
        _targets.value = Targets.Loading
        _targets.value = try {
            val snap = Ray.call(app) { it.status() }.toSnapshot()
            Targets.Ready(shareTargets(snap, Pins.get(app).ids.value))
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Targets.Failed(Sender.failure(e))
        } catch (e: LinkageError) {
            Targets.Failed("This build is missing its network library.")
        }
    }

    /** Sends every item to [target], one after another; it goes on if the screen closes. */
    fun sendTo(target: ShareTarget) {
        val list = _items.value.orEmpty()
        if (list.isEmpty() || _send.value is SendUi.Sending) return
        _send.value = SendUi.Sending(target.name, 0, list.size)
        Sender.scope.launch {
            var sent = 0
            var reason: String? = null
            for ((i, item) in list.withIndex()) {
                try {
                    Sender.send(app, item, target.nodeId)
                    sent++
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    if (reason == null) reason = Sender.failure(e)
                }
                _send.value = SendUi.Sending(target.name, i + 1, list.size)
            }
            _send.value = SendUi.Finished(target.name, sent, list.size - sent, reason)
        }
    }
}
