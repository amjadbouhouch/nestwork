package dev.nestwork.android.core

import android.content.Context
import java.io.File
import java.util.concurrent.Executors
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.withTimeout
import uniffi.ray_mobile.Node
import uniffi.ray_mobile.RayException
import uniffi.ray_mobile.errorMessage
import xyz.rayfish.android.RustlsInit

/** A Rayfish call that failed; [message] is safe to show (never holds codes or keys). */
class RayFailure(message: String) : Exception(message)

/**
 * Which thread a call runs on. [Lifecycle] holds the calls the tunnel depends on (start, status,
 * up, stop, DNS); each is bounded inside ray-mobile too, so the queue always drains.
 * [Network] holds calls that wait on another device with no limit of their own in ray-mobile
 * (join, wake_peer, send_file): one of them stuck never delays a Disconnect. [Files] holds
 * `accept_file_offer`, which blocks until the whole file has arrived; it has
 * [MAX_RECEIVES] threads, so that many receives run side by side and never block the others.
 */
enum class Lane { Lifecycle, Network, Files }

/**
 * The process's one Rayfish node, and the only way to call it (AGENTS.md: every `Node` call
 * off the main thread, on the Rayfish executor, with a timeout).
 *
 * UniFFI calls block. Calls on one [Lane] run one at a time, in order, on that lane's thread
 * (ray-mobile's `Node` is safe to call from several threads). A caller that stops waiting
 * (timeout, screen gone) does not stop the call, which finishes on its thread.
 */
object Ray {
    private fun lane(name: String, threads: Int = 1) = CoroutineScope(
        SupervisorJob() + Executors.newFixedThreadPool(threads) { r -> Thread(r, name).apply { isDaemon = true } }
            .asCoroutineDispatcher(),
    )
    private val lifecycle = lane("rayfish")
    private val network = lane("rayfish-net")
    private val files = lane("rayfish-files", MAX_RECEIVES)

    private var node: Node? = null

    @Synchronized
    private fun node(context: Context): Node = node ?: run {
        RustlsInit.ensureInitialized(context)
        val dir = File(context.applicationContext.filesDir, "rayfish").apply { mkdirs() }
        Node(dir.absolutePath).also { node = it }
    }

    /** Runs [block] on [lane]'s thread; throws [RayFailure] on a Rayfish error or after [timeoutMs]. */
    suspend fun <T> call(
        context: Context,
        timeoutMs: Long = DEFAULT_TIMEOUT_MS,
        lane: Lane = Lane.Lifecycle,
        block: (Node) -> T,
    ): T {
        val app = context.applicationContext
        val scope = when (lane) {
            Lane.Lifecycle -> lifecycle
            Lane.Network -> network
            Lane.Files -> files
        }
        val work = scope.async {
            try {
                block(node(app))
            } catch (e: RayException) {
                throw RayFailure(errorMessage(e))
            }
        }
        return try {
            withTimeout(timeoutMs) { work.await() }
        } catch (e: TimeoutCancellationException) {
            throw RayFailure("Rayfish did not answer in time.")
        }
    }

    const val DEFAULT_TIMEOUT_MS = 10_000L

    /** Longer than ray-mobile's own start limit, so its error (not ours) reaches the screen. */
    const val START_TIMEOUT_MS = 50_000L

    /** Longer than ray-mobile's own shutdown limit for `stop()`. */
    const val STOP_TIMEOUT_MS = 20_000L

    /** `join` waits on the network: the coordinator's answer. */
    const val JOIN_TIMEOUT_MS = 60_000L

    /** `wake_peer` blocks for up to the core's lazy-dial timeout. */
    const val WAKE_TIMEOUT_MS = 20_000L

    /**
     * `send_file` imports the file into Rayfish's store, then delivers the offer (bounded by
     * the core's 20 s offer dial; an offline peer's offer is queued instead).
     */
    const val SEND_TIMEOUT_MS = 120_000L

    /**
     * `accept_file_offer` returns when the receive ends. Rayfish bounds a blocking accept
     * itself (it stops retrying sooner than a receive nobody waits on, and keeps what arrived);
     * this outer limit only frees the receive slot if it never answers.
     */
    const val ACCEPT_TIMEOUT_MS = 6 * 60 * 60_000L

    /** Receives at once (desktop F-2: `MAX_AUTO_ACCEPTS`). */
    const val MAX_RECEIVES = 2
}
