package dev.nestwork.android.files

import dev.nestwork.android.core.Snapshot
import dev.nestwork.android.ui.cleanName

/** A device the share sheet can send to. */
data class ShareTarget(val nodeId: String, val name: String, val online: Boolean, val active: Boolean, val pinned: Boolean)

/**
 * Every device on the phone's networks once (a device on two networks is one target): pinned
 * first, then with a live link, then reachable, then by name.
 */
fun shareTargets(snapshot: Snapshot, pinned: Set<String>): List<ShareTarget> {
    val byId = LinkedHashMap<String, ShareTarget>()
    for (n in snapshot.networks) for (d in n.devices) {
        val t = ShareTarget(d.nodeId, cleanName(d.name).ifEmpty { d.nodeId.take(10) }, d.online, d.active, d.nodeId in pinned)
        val seen = byId[d.nodeId]
        // The same device seen on two networks: keep its best state.
        byId[d.nodeId] = if (seen == null) t else seen.copy(online = seen.online || t.online, active = seen.active || t.active)
    }
    return byId.values.sortedWith(
        compareByDescending<ShareTarget> { it.pinned }
            .thenByDescending { it.active }
            .thenByDescending { it.online }
            .thenBy(String.CASE_INSENSITIVE_ORDER) { it.name }
            .thenBy { it.nodeId },
    )
}

/**
 * Whether the share sheet may read [scheme]://[authority]: only another app's content
 * provider. Never `file://` (it could name this app's own private files, such as Rayfish's key)
 * and never a provider of this app ([ownPackage] and its sub-authorities), so no app can make
 * Nestwork send its own files.
 */
fun shareableUri(scheme: String?, authority: String?, ownPackage: String): Boolean {
    if (!scheme.equals("content", ignoreCase = true)) return false
    val a = authority?.lowercase() ?: return false
    if (a.isEmpty()) return false
    val own = ownPackage.lowercase()
    return a != own && !a.startsWith("$own.")
}

/** "photo.jpg", "photo.jpg and 1 more", "3 files". */
fun shareSummary(names: List<String>): String = when (names.size) {
    0 -> "Nothing to send"
    1 -> names[0]
    2 -> "${names[0]} and 1 more"
    else -> "${names.size} files"
}
