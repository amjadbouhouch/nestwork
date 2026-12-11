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

    /** [pinned]: pinned devices across networks, each once; they are not repeated below. */
    data class Ready(val pinned: List<DeviceRow>, val networks: List<NetworkRow>) : HomeState
}

data class NetworkRow(
    val name: String,
    val myName: String,
    val myIpv6: String,
    val state: NetworkState,
    val reason: String?,
    val devices: List<DeviceRow>,
)

data class DeviceRow(
    val key: String,
    val nodeId: String,
    /** Rayfish's network name, as is: for lookups only. Show [networkLabel]. */
    val network: String,
    val networkLabel: String,
    val name: String,
    val ipv6: String,
    val online: Boolean,
    val active: Boolean,
    /** `<host>.<network>.ray` when both are valid DNS labels; never peer text otherwise. */
    val rayName: String?,
    val pinned: Boolean,
)

/** Rayfish's answers over time: what [homeState] turns into a screen. */
sealed interface Feed {
    data object Starting : Feed
    data class Failed(val message: String) : Feed
    data class Data(val snapshot: Snapshot) : Feed
}

fun homeState(feed: Feed, pinned: Set<String> = emptySet(), query: String = ""): HomeState = when (feed) {
    Feed.Starting -> HomeState.Starting
    is Feed.Failed -> HomeState.Failed(feed.message)
    is Feed.Data -> homeState(feed.snapshot, pinned, query)
}

fun homeState(snapshot: Snapshot, pinned: Set<String> = emptySet(), query: String = ""): HomeState {
    if (snapshot.networks.isEmpty()) return HomeState.NoNetwork(snapshot.myIpv6)
    val q = query.trim()
    val pinnedRows = LinkedHashMap<String, DeviceRow>()
    val networks = snapshot.networks.map { n ->
        val rows = n.devices.map { it.toRow(n.name, it.nodeId in pinned) }.filter { matches(it, q) }.sortedWith(rowOrder)
        rows.filter { it.pinned }.forEach { pinnedRows.putIfAbsent(it.nodeId, it.copy(key = "pin:" + it.nodeId)) }
        NetworkRow(
            name = cleanName(n.name),
            myName = cleanName(n.myName).ifBlank { "This device" },
            myIpv6 = n.myIpv6,
            state = n.state,
            reason = n.reason?.let(::cleanName),
            devices = rows.filterNot { it.pinned },
        )
    }
    return HomeState.Ready(pinned = pinnedRows.values.sortedWith(rowOrder), networks = networks)
}

/** Online first, then by name (case-insensitive), then by id so the order never flickers. */
private val rowOrder = compareByDescending<DeviceRow> { it.online }
    .thenBy(String.CASE_INSENSITIVE_ORDER) { it.name }
    .thenBy { it.nodeId }

/** The peer's hostname, or the start of its endpoint id when it has none. */
fun displayName(d: Device): String = cleanName(d.name).ifEmpty { d.nodeId.take(8) }

/**
 * Peer-supplied text made safe to show: no control or invisible characters (bidi overrides,
 * zero-width), trimmed, at most 63 characters (a DNS label's length).
 */
fun cleanName(s: String): String =
    s.filterNot { it.isISOControl() || Character.getType(it) == Character.FORMAT.toInt() }.trim().take(63)

/** Rayfish's label rule (nest-core `check_ray_label`): 1-63 of a-z, 0-9, '-', no '-' at either end. */
fun isRayLabel(s: String): Boolean =
    s.length in 1..63 && !s.startsWith('-') && !s.endsWith('-') && s.all { it in 'a'..'z' || it in '0'..'9' || it == '-' }

/** `<host>.<network>.ray` (Magic DNS), like the desktop app's `mesh_name`. */
fun meshName(host: String, network: String): String? =
    if (isRayLabel(host) && isRayLabel(network)) "$host.$network.ray" else null

private fun matches(r: DeviceRow, q: String): Boolean =
    q.isEmpty() || r.name.contains(q, ignoreCase = true) || r.ipv6.contains(q, ignoreCase = true) ||
        (r.rayName?.contains(q, ignoreCase = true) ?: false)

private fun Device.toRow(network: String, pinned: Boolean) = DeviceRow(
    key = "dev:$network:$nodeId",
    nodeId = nodeId,
    network = network,
    networkLabel = cleanName(network),
    name = displayName(this),
    ipv6 = ipv6,
    online = online,
    active = active,
    rayName = meshName(name, network),
    pinned = pinned,
)

/** Finds a device row anywhere on the screen by endpoint id and network (for its detail page). */
fun HomeState.Ready.find(nodeId: String, network: String): DeviceRow? =
    (pinned + networks.flatMap { it.devices }).firstOrNull { it.nodeId == nodeId && it.network == network }
        ?: pinned.firstOrNull { it.nodeId == nodeId }

/**
 * Start Rayfish, then a fresh status every [pollMs] while collected. A failed start or status
 * (or a native library that does not load) gives [Feed.Failed] and waits for [retry]. Errors are
 * turned into messages by [describe]; cancellation is never caught.
 */
fun feedFlow(
    start: suspend () -> Unit,
    status: suspend () -> Snapshot,
    retry: Flow<Unit>,
    describe: (Throwable) -> String,
    pollMs: Long,
): Flow<Feed> = flow {
    suspend fun FlowCollector<Feed>.pollForever(): Nothing {
        while (true) {
            emit(Feed.Data(status()))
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
        emit(Feed.Failed(describe(error)))
        retry.first()
        emit(Feed.Starting)
    }
}

/**
 * A device's state in words. Rayfish's `Idle` (no live link right now, presumed reachable;
 * desktop says "unknown") is not shown as connected.
 */
fun statusLabel(online: Boolean, active: Boolean): String = when {
    active -> "Connected"
    online -> "Idle"
    else -> "Offline"
}
