package dev.nestwork.android.files

import java.net.URLDecoder
import java.net.URLEncoder

/** Where a transfer is (Rayfish `TransferState`). */
enum class TransferPhase { Offered, Transferring, Done, Failed }

/** One transfer in either direction, as the screen and notifications show it. */
data class TransferRow(
    val id: Long,
    val outgoing: Boolean,
    /** The device's name when known, else its short endpoint id. Peer text: show, never run. */
    val peer: String,
    val name: String,
    val size: Long,
    val transferred: Long,
    val phase: TransferPhase,
)

/** An offer that waits: for the user (approval on, or after a failure) or for room. */
data class WaitingOffer(val id: Long, val from: String, val name: String, val size: Long, val reason: String?)

/** A file saved to Downloads/Nestwork. [uri] opens it; [mime] is what it was saved as. */
data class ReceivedFile(
    val name: String,
    val from: String,
    val size: Long,
    val uri: String,
    val mime: String,
    val atMs: Long,
)

data class FilesUi(
    val approval: Boolean = false,
    val waiting: List<WaitingOffer> = emptyList(),
    val transfers: List<TransferRow> = emptyList(),
    val received: List<ReceivedFile> = emptyList(),
)

/** Received files kept at most (newest first), as desktop's `MAX_RECENT`. */
const val MAX_RECEIVED = 20

/** Longest file name kept, in characters (the extension survives the cut). */
const val MAX_NAME_CHARS = 120

/**
 * A file name safe to show and to create under a folder of ours: the last path segment only,
 * no control or format characters (bidi overrides included), no leading dots (no hidden file,
 * never `.` or `..`), at most [MAX_NAME_CHARS] characters. Never empty.
 */
fun cleanFileName(raw: String?): String {
    val last = (raw ?: "").substringAfterLast('/').substringAfterLast('\\')
    val kept = buildString {
        last.codePoints().forEach { cp ->
            val t = Character.getType(cp)
            // Unpaired surrogates (SURROGATE) cannot be a file name; FORMAT holds the bidi controls.
            if (Character.isISOControl(cp) || t == Character.FORMAT.toInt() || t == Character.SURROGATE.toInt()) return@forEach
            appendCodePoint(cp)
        }
    }.trim().trimStart('.').trim()
    if (kept.isEmpty()) return "file"
    if (kept.codePointCount(0, kept.length) <= MAX_NAME_CHARS) return kept
    val dot = kept.lastIndexOf('.')
    val ext = if (dot > 0 && kept.length - dot <= 16) kept.substring(dot) else ""
    val stem = kept.substring(0, kept.length - ext.length)
    return takeCodePoints(stem, MAX_NAME_CHARS - ext.length).trimEnd() + ext
}

private fun takeCodePoints(s: String, n: Int): String {
    if (n <= 0) return ""
    val end = if (s.codePointCount(0, s.length) <= n) s.length else s.offsetByCodePoints(0, n)
    return s.substring(0, end)
}

/** "0 B", "999 B", "1.2 KB", "34 MB", "1.5 GB": decimal units, as Android's own Files app. */
fun formatSize(bytes: Long): String {
    if (bytes < 1000) return "${bytes.coerceAtLeast(0)} B"
    val units = arrayOf("KB", "MB", "GB", "TB")
    var v = bytes / 1000.0
    var i = 0
    while (v >= 999.95 && i < units.lastIndex) {
        v /= 1000.0
        i++
    }
    return if (v < 10) String.format(java.util.Locale.ROOT, "%.1f %s", v, units[i])
    else String.format(java.util.Locale.ROOT, "%.0f %s", v, units[i])
}

/** Whole percent of [done] out of [total], 0..100; 0 when the size is unknown. */
fun percent(done: Long, total: Long): Int =
    if (total <= 0) 0 else (done.coerceIn(0, total).toDouble() * 100 / total).toInt()

/**
 * The name to show for a device Rayfish names by its short endpoint id (an id prefix): the
 * device's name from the status when one id starts with it, else the short id itself.
 */
fun peerName(shortId: String, names: Map<String, String>): String {
    if (shortId.isEmpty()) return "a device"
    val hit = names.entries.firstOrNull { it.key.startsWith(shortId, ignoreCase = true) }?.value
    return hit?.takeIf { it.isNotBlank() } ?: shortId
}

/** [file] first, the rest after it, at most [MAX_RECEIVED]. */
fun addReceived(list: List<ReceivedFile>, file: ReceivedFile): List<ReceivedFile> =
    (listOf(file) + list).take(MAX_RECEIVED)

/** One line per file, each field URL-encoded and tab-separated (a format that never needs a parser). */
fun encodeReceived(list: List<ReceivedFile>): String = list.joinToString("\n") { f ->
    listOf(f.name, f.from, f.size.toString(), f.uri, f.mime, f.atMs.toString()).joinToString("\t") { enc(it) }
}

/** Reads [encodeReceived]'s text; a line it cannot read is skipped. */
fun decodeReceived(text: String?): List<ReceivedFile> {
    if (text.isNullOrEmpty()) return emptyList()
    return text.split('\n').mapNotNull { line ->
        val p = line.split('\t')
        if (p.size != 6) return@mapNotNull null
        runCatching {
            ReceivedFile(dec(p[0]), dec(p[1]), dec(p[2]).toLong(), dec(p[3]), dec(p[4]), dec(p[5]).toLong())
        }.getOrNull()
    }.take(MAX_RECEIVED)
}

private fun enc(s: String) = URLEncoder.encode(s, "UTF-8")
private fun dec(s: String) = URLDecoder.decode(s, "UTF-8")

/**
 * The type to save a file as: from its extension when the platform knows it ([byExtension]),
 * else the sender's type when it is well formed, else `application/octet-stream`. The
 * extension wins so MediaStore never renames the file to fit a type the sender claimed.
 */
fun saveMime(byExtension: String?, offered: String?): String {
    val ok = Regex("^[a-z0-9][a-z0-9.+-]*/[a-z0-9][a-z0-9.+-]*$")
    byExtension?.lowercase()?.takeIf { ok.matches(it) }?.let { return it }
    offered?.lowercase()?.substringBefore(';')?.trim()?.takeIf { ok.matches(it) }?.let { return it }
    return "application/octet-stream"
}

/** Transfers still moving (or offered and not yet taken), for "In progress". */
fun filesLive(ui: FilesUi): List<TransferRow> =
    ui.transfers.filter { it.phase == TransferPhase.Offered || it.phase == TransferPhase.Transferring }

/** "To mac · waiting for it to take the file", "From mac · 1.2 MB of 5.0 MB". */
fun transferLabel(t: TransferRow): String {
    val who = if (t.outgoing) "To ${t.peer}" else "From ${t.peer}"
    return if (t.phase == TransferPhase.Offered && t.outgoing) "$who · waiting for it to take the file"
    else "$who · ${formatSize(t.transferred)} of ${formatSize(t.size)}"
}
