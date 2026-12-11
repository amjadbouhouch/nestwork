package dev.nestwork.android.files

import dev.nestwork.android.files.ReceivePolicy.Companion.FREE_SPACE_MARGIN
import dev.nestwork.android.files.ReceivePolicy.Companion.MAX_PER_SENDER_HOUR
import dev.nestwork.android.files.ReceivePolicy.Companion.NOT_ENOUGH_SPACE
import dev.nestwork.android.files.ReceivePolicy.Companion.SENDER_WINDOW_MS
import dev.nestwork.android.files.ReceivePolicy.Companion.TOO_MANY
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ReceivePolicyTest {
    private val plenty = 100L shl 30
    private fun offer(id: Long, from: String = "aaaa", size: Long = 1000) = Offer(id, from, "f$id", size)

    @Test fun noOffersNothingToDo() {
        val p = ReceivePolicy().plan(emptyList(), 0, plenty, approval = false, nowMs = 0)
        assertTrue(p.accept.isEmpty())
        assertTrue(p.waiting.isEmpty())
    }

    @Test fun oneOfferIsAcceptedOnItsOwn() {
        val p = ReceivePolicy().plan(listOf(offer(1)), 0, plenty, false, 0)
        assertEquals(listOf(1L), p.accept.map { it.id })
    }

    @Test fun threeAtOnceTwoRunOneWaitsOldestFirst() {
        val policy = ReceivePolicy()
        val p = policy.plan(listOf(offer(3), offer(1), offer(2)), 0, plenty, false, 0)
        assertEquals(listOf(1L, 2L), p.accept.map { it.id })
        assertEquals(mapOf(3L to null), p.waiting)
        // Next look while both still run: still waiting, nothing new.
        val again = policy.plan(listOf(offer(3)), 0, plenty, false, 1)
        assertTrue(again.accept.isEmpty())
        // One ends: the third goes.
        policy.finished(1, null)
        assertEquals(listOf(3L), policy.plan(listOf(offer(3)), 0, plenty, false, 2).accept.map { it.id })
    }

    @Test fun rayfishMovingReceivesTakeSlotsToo() {
        val p = ReceivePolicy().plan(listOf(offer(1), offer(2)), incomingMoving = 1, freeBytes = plenty, approval = false, nowMs = 0)
        assertEquals(listOf(1L), p.accept.map { it.id })
        val none = ReceivePolicy().plan(listOf(offer(1)), incomingMoving = 2, freeBytes = plenty, approval = false, nowMs = 0)
        assertTrue(none.accept.isEmpty())
    }

    @Test fun approvalOnAcceptsNothing() {
        val p = ReceivePolicy().plan(listOf(offer(1), offer(2)), 0, plenty, approval = true, nowMs = 0)
        assertTrue(p.accept.isEmpty())
        assertEquals(mapOf(1L to null, 2L to null), p.waiting)
    }

    @Test fun noFileTypeExceptions() {
        // Owner decision 2026-12-11: an .apk or a bidi-trick name is accepted like any file.
        val apk = Offer(1, "aaaa", "app.apk", 10)
        val bidi = Offer(2, "aaaa", "photo‮gpj.exe", 10)
        assertEquals(listOf(1L, 2L), ReceivePolicy().plan(listOf(apk, bidi), 0, plenty, false, 0).accept.map { it.id })
    }

    @Test fun aFailedReceiveWaitsWithItsReasonAndIsNotRetried() {
        val policy = ReceivePolicy()
        policy.plan(listOf(offer(1)), 0, plenty, false, 0)
        policy.finished(1, "the sender went away")
        val p = policy.plan(listOf(offer(1)), 0, plenty, false, 1)
        assertTrue(p.accept.isEmpty())
        assertEquals("the sender went away", p.waiting[1])
        // A manual Accept clears the failure.
        policy.started(offer(1), 2)
        assertTrue(policy.isRunning(1))
        assertFalse(1L in policy.plan(listOf(offer(1)), 0, plenty, false, 3).waiting)
    }

    @Test fun spaceCountsThreeTimesTheFileAndTheMargin() {
        val size = 100L shl 20
        val justEnough = FREE_SPACE_MARGIN + 3 * size
        assertEquals(1, ReceivePolicy().plan(listOf(offer(1, size = size)), 0, justEnough, false, 0).accept.size)
        val short = ReceivePolicy().plan(listOf(offer(1, size = size)), 0, justEnough - 1, false, 0)
        assertTrue(short.accept.isEmpty())
        assertEquals(NOT_ENOUGH_SPACE, short.waiting[1])
    }

    @Test fun runningReceivesReserveTheirSpace() {
        val size = 100L shl 20
        val free = FREE_SPACE_MARGIN + 3 * size + 3 * size - 1
        val p = ReceivePolicy().plan(listOf(offer(1, size = size), offer(2, size = size)), 0, free, false, 0)
        assertEquals(listOf(1L), p.accept.map { it.id })
        assertEquals(NOT_ENOUGH_SPACE, p.waiting[2])
    }

    @Test fun hugeSizeNeverOverflowsIntoAnAccept() {
        val p = ReceivePolicy().plan(listOf(offer(1, size = Long.MAX_VALUE)), 0, plenty, false, 0)
        assertEquals(NOT_ENOUGH_SPACE, p.waiting[1])
        val neg = ReceivePolicy().plan(listOf(offer(2, size = -5)), 0, plenty, false, 0)
        assertEquals(listOf(2L), neg.accept.map { it.id })
    }

    @Test fun noSpaceAtAllWaits() {
        assertEquals(NOT_ENOUGH_SPACE, ReceivePolicy().plan(listOf(offer(1, size = 0)), 0, 0, false, 0).waiting[1])
    }

    @Test fun senderCapPerHour() {
        val policy = ReceivePolicy()
        var id = 0L
        repeat(MAX_PER_SENDER_HOUR) {
            id++
            policy.plan(listOf(offer(id, "busy")), 0, plenty, false, 1_000)
            policy.finished(id, null)
        }
        val over = policy.plan(listOf(offer(1000, "busy"), offer(1001, "other")), 0, plenty, false, 2_000)
        assertEquals(listOf(1001L), over.accept.map { it.id })
        assertEquals(TOO_MANY, over.waiting[1000])
        assertTrue(policy.needsRecheck(over))
        policy.finished(1001, null)
        // An hour after those accepts, the sender may send again.
        val later = policy.plan(listOf(offer(1000, "busy")), 0, plenty, false, 1_000 + SENDER_WINDOW_MS)
        assertEquals(listOf(1000L), later.accept.map { it.id })
    }

    @Test fun recheckOnlyForTimedWaits() {
        val policy = ReceivePolicy()
        assertFalse(policy.needsRecheck(policy.plan(listOf(offer(1)), 0, plenty, approval = true, nowMs = 0)))
        assertTrue(policy.needsRecheck(ReceivePolicy().plan(listOf(offer(1)), 0, 0, false, 0)))
    }
}
