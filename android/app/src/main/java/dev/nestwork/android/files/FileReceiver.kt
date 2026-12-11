package dev.nestwork.android.files

import android.content.Context
import android.os.StatFs
import android.util.Log
import dev.nestwork.android.core.Lane
import dev.nestwork.android.core.Ray
import dev.nestwork.android.core.RayFailure
import dev.nestwork.android.ui.cleanName
import java.io.File
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.ray_mobile.FileChangeListener
import uniffi.ray_mobile.FileWatch
import uniffi.ray_mobile.TransferState

/**
 * Receives files while connected (owner decisions 2026-12-11, docs/android-plan.md AF): the VPN
 * service starts one after Rayfish is up and stops it on Disconnect.
 *
 * Rayfish pushes a change ([FileChangeListener], coalesced by ray-mobile); each change runs
 * one reconcile: read the offers and transfers, let [ReceivePolicy] pick what to accept, show
 * the lists and notifications. Nothing polls, except a recheck 30 s later while an offer waits
 * for space or for its sender's hour. All state here is touched on one thread ([logic]).
 *
 * An accepted file goes to `incoming/<offer id>/` in the app's own external folder, then to Downloads/Nestwork
 * ([Downloads.publish]); the staged copy is deleted on every path. Logs carry ids, sizes and
 * error kinds only: no file names.
 */
class FileReceiver(context: Context) {
    private val app = context.applicationContext

    @OptIn(ExperimentalCoroutinesApi::class)
    private val logic = Dispatchers.Default.limitedParallelism(1)
    private val scope = CoroutineScope(SupervisorJob() + logic)
    private val pokes = Channel<Unit>(Channel.CONFLATED)
    private val policy = ReceivePolicy()
    private val notes = FileNotes(app)

    private var watch: FileWatch? = null
    private var recheck: Job? = null
    private var offers: Map<Long, Pair<Offer, String>> = emptyMap()
    private var names: Map<String, String> = emptyMap()

    /**
     * Where Rayfish writes an accepted file. The app's own folder on shared storage, not
     * `filesDir`: Rayfish names the finished file with a hard link, which Android's private app
     * storage refuses with EACCES (Rayfish falls back to a rename only on EPERM, which shared
     * storage answers; rf:src/daemon/file_service/receive_dest.rs `rename_no_replace`).
     * No permission needed for this folder.
     */
    private val incoming: File
        get() = File(app.getExternalFilesDir(null) ?: app.filesDir, "incoming")

    fun start() {
        FilesHub.load(app)
        FilesHub.receiver = this
        scope.launch {
            // Left by a receive the process did not finish (killed, disconnected).
            withContext(Dispatchers.IO) { incoming.deleteRecursively() }
            for (p in pokes) reconcile()
        }
        scope.launch {
            try {
                val w = Ray.call(app) { it.watchFiles(Listener(pokes)) }
                if (scope.isActiveScope()) watch = w else cancelWatch(w)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                // Still works on pokes from the app (approval switch, accept); logged once.
                Log.w(TAG, "file watch not started: ${e.javaClass.simpleName}")
            }
        }
        poke()
    }

    /** Disconnect: stop watching, clear what moved. Rayfish's stop ends running receives. */
    fun stop() {
        if (FilesHub.receiver === this) FilesHub.receiver = null
        scope.launch(NonCancellable) {
            watch?.let(::cancelWatch)
            watch = null
            notes.clearLive()
            FilesHub.setLive(emptyList(), emptyList())
            scope.cancel()
        }
    }

    fun poke() {
        pokes.trySend(Unit)
    }

    /** Accept by hand (approval on, or after a failure): no limits apply, as on desktop. */
    fun accept(id: Long) {
        scope.launch {
            val (offer, mime) = offers[id] ?: return@launch
            if (policy.isRunning(id)) return@launch
            policy.started(offer, System.currentTimeMillis())
            receive(offer, mime)
            poke()
        }
    }

    fun decline(id: Long) {
        scope.launch {
            try {
                Ray.call(app, lane = Lane.Network) { it.rejectFileOffer(id.toULong()) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "decline $id failed: ${e.javaClass.simpleName}")
            }
            poke()
        }
    }

    fun cancelTransfer(id: Long) {
        scope.launch {
            try {
                Ray.call(app, lane = Lane.Network) { it.cancelTransfer(id.toULong()) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "cancel $id failed: ${e.javaClass.simpleName}")
            }
            poke()
        }
    }

    private suspend fun reconcile() {
        try {
            val listed = Ray.call(app) { it.listFileOffers() }
            val transfers = Ray.call(app) { it.listTransfers() }
            names = Ray.call(app) { it.status() }.networks
                .flatMap { n -> n.peers.map { it.nodeId to cleanName(it.hostname) } }
                .toMap()
            offers = listed.associate { o ->
                val offer = Offer(o.id.toLong(), o.from, cleanFileName(o.filename), o.size.toLong())
                offer.id to (offer to o.mimeType)
            }
            val moving = transfers.count { !it.outgoing && it.state == TransferState.TRANSFERRING }
            val approval = FilesHub.approval(app)
            val plan = policy.plan(offers.values.map { it.first }, moving, freeBytes(), approval, System.currentTimeMillis())
            for (o in plan.accept) {
                val mime = offers[o.id]?.second.orEmpty()
                scope.launch { receive(o, mime); poke() }
            }
            val waiting = plan.waiting.mapNotNull { (id, reason) ->
                val o = offers[id]?.first ?: return@mapNotNull null
                WaitingOffer(id, peerName(o.from, names), o.name, o.size, reason)
            }
            val rows = transfers.map { t ->
                TransferRow(
                    id = t.id.toLong(),
                    outgoing = t.outgoing,
                    peer = peerName(t.peer, names),
                    name = cleanFileName(t.filename),
                    size = t.size.toLong(),
                    transferred = t.transferred.toLong(),
                    phase = when (t.state) {
                        TransferState.OFFERED -> TransferPhase.Offered
                        TransferState.TRANSFERRING -> TransferPhase.Transferring
                        TransferState.DONE -> TransferPhase.Done
                        TransferState.FAILED -> TransferPhase.Failed
                    },
                )
            }
            FilesHub.setLive(waiting, rows)
            notes.transfers(rows)
            notes.offers(waiting, approval)
            if (policy.needsRecheck(plan) && recheck?.isActive != true) {
                recheck = scope.launch {
                    delay(RECHECK_MS)
                    poke()
                }
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Log.w(TAG, "files not read: ${e.javaClass.simpleName}")
        }
    }

    /** Accepts [offer] into its staging folder, then publishes it. Runs until the file is in. */
    private suspend fun receive(offer: Offer, offeredMime: String) {
        val dir = File(incoming, offer.id.toString())
        var error: String? = null
        try {
            withContext(Dispatchers.IO) {
                dir.deleteRecursively()
                if (!dir.mkdirs()) throw IOException("staging folder not made")
            }
            Ray.call(app, Ray.ACCEPT_TIMEOUT_MS, Lane.Files) { it.acceptFileOffer(offer.id.toULong(), dir.absolutePath) }
            val saved = withContext(Dispatchers.IO) {
                val staged = dir.listFiles()?.filter { it.isFile }?.maxByOrNull { it.lastModified() }
                    ?: throw IOException("Rayfish saved no file")
                val name = cleanFileName(staged.name)
                val mime = Downloads.mimeFor(name, offeredMime)
                val size = staged.length()
                val uri = Downloads.publish(app, staged, name, mime)
                ReceivedFile(name, peerName(offer.from, names), size, uri.toString(), mime, System.currentTimeMillis())
            }
            FilesHub.addReceived(app, saved)
            notes.received(saved, offer.id)
            Log.i(TAG, "received offer ${offer.id} (${saved.size} bytes)")
        } catch (e: CancellationException) {
            error = "Stopped"
            throw e
        } catch (e: Exception) {
            error = describe(e)
            Log.w(TAG, "receive ${offer.id} failed: ${e.javaClass.simpleName}")
            notes.failed("Could not receive ${offer.name}", error, offer.id)
        } finally {
            withContext(NonCancellable + Dispatchers.IO) { dir.deleteRecursively() }
            policy.finished(offer.id, error)
        }
    }

    private fun freeBytes(): Long = try {
        StatFs(app.filesDir.path).availableBytes
    } catch (_: IllegalArgumentException) {
        0
    }

    private fun CoroutineScope.isActiveScope() = coroutineContext[Job]?.isActive == true

    /** Rayfish calls it on its own thread; it must never block there. */
    private class Listener(private val pokes: Channel<Unit>) : FileChangeListener {
        override fun onChange() {
            pokes.trySend(Unit)
        }
    }

    private companion object {
        const val TAG = "NestFiles"
        const val RECHECK_MS = 30_000L

        fun cancelWatch(w: FileWatch) {
            runCatching { w.cancel() }
            runCatching { w.close() }
        }

        fun describe(e: Exception): String = when (e) {
            is RayFailure -> e.message ?: "Rayfish failed."
            is IOException -> "Could not save the file to Downloads."
            is SecurityException -> "Android did not let Nestwork save the file."
            else -> "Something went wrong (${e.javaClass.simpleName})."
        }
    }
}
