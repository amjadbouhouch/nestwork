package dev.nestwork.android.ui

import dev.nestwork.android.core.Device
import dev.nestwork.android.core.NetworkState
import dev.nestwork.android.core.Snapshot
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.FlowCollector
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.flow

/** What the home screen shows. No Android types: tested on the JVM. */
sealed interface HomeState {
    data object Starting : HomeState
    data class Failed(val message: String) : HomeState
    data class NoNetwork(val myIpv6: String) : HomeState
    data class Ready(val networks: List<NetworkRow>) : HomeState
}

data class NetworkRow(
    val name: String,
    val myName: String,
    val myIpv6: String,
    val state: NetworkState,
    val reason: String?,
    val devices: List<DeviceRow>,
)

data class DeviceRow(val key: String, val name: String, val ipv6: String, val online: Boolean)

fun homeState(snapshot: Snapshot): HomeState =
    if (snapshot.networks.isEmpty()) {
        HomeState.NoNetwork(snapshot.myIpv6)
    } else {
        HomeState.Ready(
            snapshot.networks.map { n ->
                NetworkRow(
                    name = n.name,
                    myName = n.myName.ifBlank { "This device" },
                    myIpv6 = n.myIpv6,
                    state = n.state,
                    reason = n.reason,
                    devices = sortDevices(n.devices).map { it.toRow() },
                )
            },
        )
    }

/** Online first, then by name (case-insensitive), then by id so the order never flickers. */
fun sortDevices(devices: List<Device>): List<Device> =
    devices.sortedWith(
        compareByDescending<Device> { it.online }
            .thenBy(String.CASE_INSENSITIVE_ORDER) { displayName(it) }
            .thenBy { it.nodeId },
    )

/** The peer's hostname, or the start of its endpoint id when it has none. */
fun displayName(d: Device): String = d.name.trim().ifEmpty { d.nodeId.take(8) }

private fun Device.toRow() = DeviceRow(key = nodeId, name = displayName(this), ipv6 = ipv6, online = online)

/**
 * Start Rayfish, then show a fresh status every [pollMs] while collected. A failed start or
 * status (or a native library that does not load) shows [HomeState.Failed] and waits for
 * [retry]. Errors are turned into messages
 * by [describe]; cancellation is never caught.
 */
fun homeFlow(
    start: suspend () -> Unit,
    status: suspend () -> Snapshot,
    retry: Flow<Unit>,
    describe: (Throwable) -> String,
    pollMs: Long,
): Flow<HomeState> = flow {
    suspend fun FlowCollector<HomeState>.pollForever(): Nothing {
        while (true) {
            emit(homeState(status()))
            delay(pollMs)
        }
    }
    while (true) {
        val error = try {
            start()
            pollForever()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            e
        } catch (e: LinkageError) {
            // UnsatisfiedLinkError: the native library is missing or broken. Show it, don't crash.
            e
        }
        emit(HomeState.Failed(describe(error)))
        retry.first()
        emit(HomeState.Starting)
    }
}
