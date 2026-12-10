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
 * The process's one Rayfish node, and the only way to call it (AGENTS.md: every `Node` call
 * off the main thread, on one executor, with a timeout).
 *
 * UniFFI calls block. They run one at a time on the "rayfish" thread; a caller that stops
 * waiting (timeout, screen gone) does not stop the call, which finishes on that thread.
 */
object Ray {
    private val executor = Executors.newSingleThreadExecutor { r -> Thread(r, "rayfish").apply { isDaemon = true } }
    private val scope = CoroutineScope(SupervisorJob() + executor.asCoroutineDispatcher())

    // Touched only on the rayfish thread.
    private var node: Node? = null

    private fun node(context: Context): Node = node ?: run {
        RustlsInit.ensureInitialized(context)
        val dir = File(context.applicationContext.filesDir, "rayfish").apply { mkdirs() }
        Node(dir.absolutePath).also { node = it }
    }

    /** Runs [block] on the rayfish thread; throws [RayFailure] on a Rayfish error or after [timeoutMs]. */
    suspend fun <T> call(context: Context, timeoutMs: Long = DEFAULT_TIMEOUT_MS, block: (Node) -> T): T {
        val app = context.applicationContext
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
}
