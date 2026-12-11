package dev.nestwork.android.files

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import android.util.Log
import dev.nestwork.android.core.Lane
import dev.nestwork.android.core.Ray
import dev.nestwork.android.core.RayFailure
import java.io.File
import java.io.IOException
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.withContext

/** One item another app shared: its uri, cleaned name and size (null when the app does not say). */
data class SharedItem(val uri: Uri, val name: String, val size: Long?)

/**
 * Sends what another app shared. Rayfish's `send_file` reads a path, so each item is copied to
 * `cache/send/<random>/<cleaned name>` (the name Rayfish offers), sent, and the copy deleted:
 * Rayfish has copied it into its own store by then (iroh-blobs `ImportMode::Copy`). Logs carry
 * sizes and error kinds only.
 */
object Sender {
    /** Outlives the share screen, so a send the user leaves still finishes. */
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private const val TAG = "NestSend"
    private const val SEND_MARGIN = 256L shl 20

    class NoSpace : IOException("not enough free space")

    /** Reads each uri's name and size; refuses what [shareableUri] refuses. */
    fun describe(context: Context, uris: List<Uri>): List<SharedItem> = uris
        .filter { shareableUri(it.scheme, it.authority, context.packageName) }
        .distinct()
        .map { uri ->
            var name: String? = null
            var size: Long? = null
            runCatching {
                context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                    if (c.moveToFirst()) {
                        val n = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                        val s = c.getColumnIndex(OpenableColumns.SIZE)
                        if (n >= 0 && !c.isNull(n)) name = c.getString(n)
                        if (s >= 0 && !c.isNull(s)) size = c.getLong(s).takeIf { it >= 0 }
                    }
                }
            }
            SharedItem(uri, cleanFileName(name ?: uri.lastPathSegment), size)
        }

    /** Copies [item] and offers it to [nodeId]; throws [RayFailure] or [IOException]. */
    suspend fun send(context: Context, item: SharedItem, nodeId: String) {
        val app = context.applicationContext
        val dir = File(File(app.cacheDir, "send"), UUID.randomUUID().toString())
        running.incrementAndGet()
        try {
            val file = withContext(Dispatchers.IO) {
                // The copy here plus Rayfish's own, and room left for the phone.
                val need = (item.size ?: 0) * 2 + SEND_MARGIN
                if (android.os.StatFs(app.cacheDir.path).availableBytes < need) throw NoSpace()
                if (!dir.mkdirs()) throw IOException("cache folder not made")
                val f = File(dir, item.name)
                val input = app.contentResolver.openInputStream(item.uri) ?: throw IOException("nothing to read")
                input.use { i -> f.outputStream().use { o -> i.copyTo(o, 1 shl 20) } }
                f
            }
            Ray.call(app, Ray.SEND_TIMEOUT_MS, Lane.Network) { it.sendFile(file.absolutePath, nodeId) }
            Log.i(TAG, "offered ${file.length()} bytes")
        } finally {
            withContext(NonCancellable + Dispatchers.IO) { dir.deleteRecursively() }
            running.decrementAndGet()
        }
    }

    private val running = java.util.concurrent.atomic.AtomicInteger()

    /** Deletes copies left by a send the process did not finish, when no send runs now. */
    fun clearLeftovers(context: Context) {
        if (running.get() == 0) File(context.applicationContext.cacheDir, "send").deleteRecursively()
    }

    fun failure(e: Exception): String = when (e) {
        is CancellationException -> "Stopped."
        is RayFailure -> e.message ?: "Rayfish failed."
        is SecurityException -> "The app that shared it no longer lets Nestwork read it."
        is NoSpace -> "Not enough free space on this phone to send it."
        is IOException -> "Could not read the file."
        else -> "Something went wrong (${e.javaClass.simpleName})."
    }
}
