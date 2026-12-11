package dev.nestwork.android.files

/** A file a device offers this phone (Rayfish `FileOffer`, as plain values). */
data class Offer(val id: Long, val from: String, val name: String, val size: Long)

/** What [ReceivePolicy.plan] decided: offers to accept now, and why each other one waits. */
data class ReceivePlan(val accept: List<Offer>, val waiting: Map<Long, String?>)

/**
 * When an offer is accepted on its own: desktop F-2's rules (nest-core `ray/receive.rs`), with
 * the phone's own space numbers. Owner decisions 2026-12-11: accept everything unless "Require
 * approval" is on; no file-type exceptions (desktop's `needs_ok` list is not used here).
 *
 * - At most [MAX_AT_ONCE] receives at once: this app's own accepts, or Rayfish's incoming
 *   transfers that are moving, whichever is more.
 * - Each offer is tried once per run: a failure leaves it waiting for a manual Accept, with
 *   the reason.
 * - At most [MAX_PER_SENDER_HOUR] files per sender per [SENDER_WINDOW_MS].
 * - Free space, less what running receives may still write, less [SPACE_FACTOR] times the
 *   file's size, must stay at or above [FREE_SPACE_MARGIN]. The factor counts Rayfish's store,
 *   the staged file and the copy published to Downloads.
 *
 * Not thread-safe: one receiver calls it from one coroutine at a time.
 */
class ReceivePolicy {
    private val tried = LinkedHashSet<Long>()
    private val failed = LinkedHashMap<Long, String>()
    private val running = LinkedHashMap<Long, Long>()
    private val acceptedAt = HashMap<String, ArrayDeque<Long>>()

    fun isRunning(id: Long): Boolean = id in running

    fun plan(
        offers: List<Offer>,
        incomingMoving: Int,
        freeBytes: Long,
        approval: Boolean,
        nowMs: Long,
    ): ReceivePlan {
        val accept = ArrayList<Offer>()
        val waiting = LinkedHashMap<Long, String?>()
        var reserved = running.values.fold(0L) { sum, size -> plus(sum, reserve(size)) }
        var slots = MAX_AT_ONCE - maxOf(running.size, incomingMoving)
        for (offer in offers.sortedBy { it.id }) {
            if (offer.id in running) continue
            val reason = when {
                offer.id in failed -> failed[offer.id]
                approval -> null
                offer.id in tried -> null
                slots <= 0 -> null
                sentThisHour(offer.from, nowMs) >= MAX_PER_SENDER_HOUR -> TOO_MANY
                freeBytes - FREE_SPACE_MARGIN < plus(reserved, reserve(offer.size)) -> NOT_ENOUGH_SPACE
                else -> {
                    accept += offer
                    started(offer, nowMs)
                    reserved = plus(reserved, reserve(offer.size))
                    slots--
                    continue
                }
            }
            waiting[offer.id] = reason
        }
        return ReceivePlan(accept, waiting)
    }

    /** A receive started (by [plan], or a manual Accept): it holds a slot and its space. */
    fun started(offer: Offer, nowMs: Long) {
        remember(tried, offer.id)
        failed.remove(offer.id)
        running[offer.id] = offer.size.coerceAtLeast(0)
        val times = acceptedAt.getOrPut(offer.from) { ArrayDeque() }
        times.addLast(nowMs)
        while (times.size > MAX_PER_SENDER_HOUR) times.removeFirst()
    }

    /** The receive of [id] ended; [error] (safe to show) when it failed. */
    fun finished(id: Long, error: String?) {
        running.remove(id)
        if (error != null) {
            failed[id] = error
            while (failed.size > MAX_REMEMBERED) failed.remove(failed.keys.first())
        }
    }

    /** Waits on a timer (space or a sender's hour), so the receiver must look again later. */
    fun needsRecheck(plan: ReceivePlan): Boolean =
        plan.waiting.values.any { it == NOT_ENOUGH_SPACE || it == TOO_MANY }

    private fun sentThisHour(from: String, nowMs: Long): Int {
        val times = acceptedAt[from] ?: return 0
        while (times.isNotEmpty() && nowMs - times.first() >= SENDER_WINDOW_MS) times.removeFirst()
        return times.size
    }

    /** What a receive of [size] bytes may write, at most; saturates instead of overflowing. */
    private fun reserve(size: Long): Long {
        val s = size.coerceAtLeast(0)
        return if (s > Long.MAX_VALUE / SPACE_FACTOR) Long.MAX_VALUE else s * SPACE_FACTOR
    }

    private fun plus(a: Long, b: Long): Long = if (a > Long.MAX_VALUE - b) Long.MAX_VALUE else a + b

    private fun remember(set: LinkedHashSet<Long>, id: Long) {
        set.add(id)
        while (set.size > MAX_REMEMBERED) set.remove(set.first())
    }

    companion object {
        const val MAX_AT_ONCE = 2
        const val MAX_PER_SENDER_HOUR = 100
        const val SENDER_WINDOW_MS = 60 * 60_000L
        const val SPACE_FACTOR = 3L
        const val FREE_SPACE_MARGIN = 1L shl 30
        const val MAX_REMEMBERED = 4096
        const val NOT_ENOUGH_SPACE = "Not enough free space"
        const val TOO_MANY = "Too many files from this device this hour"
    }
}
