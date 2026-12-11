package dev.nestwork.android.files

import dev.nestwork.android.core.Device
import dev.nestwork.android.core.Network
import dev.nestwork.android.core.NetworkState
import dev.nestwork.android.core.Snapshot
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class FilesModelTest {
    @Test fun cleanFileNameKeepsOrdinaryNames() {
        assertEquals("photo.jpg", cleanFileName("photo.jpg"))
        assertEquals("rapport été.pdf", cleanFileName("rapport été.pdf"))
    }

    @Test fun cleanFileNameDropsPathsAndDots() {
        assertEquals("passwd", cleanFileName("../../etc/passwd"))
        assertEquals("evil.txt", cleanFileName("C:\\Windows\\evil.txt"))
        assertEquals("file", cleanFileName(".."))
        assertEquals("file", cleanFileName("."))
        assertEquals("bashrc", cleanFileName(".bashrc"))
        assertEquals("file", cleanFileName(""))
        assertEquals("file", cleanFileName(null))
        assertEquals("file", cleanFileName("dir/"))
    }

    @Test fun cleanFileNameDropsControlAndBidi() {
        assertEquals("photogpj.exe", cleanFileName("photo\u202Egpj.exe"))
        assertEquals("ab.txt", cleanFileName("a\u0000b\n.txt"))
        assertEquals("x.txt", cleanFileName("x\u200F.txt"))
        assertEquals("file", cleanFileName("\u202E\u0007"))
    }

    @Test fun cleanFileNameCutsLongNamesKeepingTheExtension() {
        val long = "a".repeat(300) + ".mp4"
        val c = cleanFileName(long)
        assertEquals(MAX_NAME_CHARS, c.length)
        assertTrue(c.endsWith(".mp4"))
        // Never splits a surrogate pair.
        val emoji = "😀".repeat(200)
        assertEquals(MAX_NAME_CHARS, cleanFileName(emoji).codePointCount(0, cleanFileName(emoji).length))
    }

    @Test fun sizes() {
        assertEquals("0 B", formatSize(0))
        assertEquals("0 B", formatSize(-3))
        assertEquals("999 B", formatSize(999))
        assertEquals("1.0 KB", formatSize(1000))
        assertEquals("1.5 MB", formatSize(1_500_000))
        assertEquals("34 MB", formatSize(34_000_000))
        assertEquals("1.0 GB", formatSize(999_999_999))
        assertEquals("2.0 GB", formatSize(2_000_000_000))
    }

    @Test fun percents() {
        assertEquals(0, percent(5, 0))
        assertEquals(50, percent(5, 10))
        assertEquals(100, percent(20, 10))
        assertEquals(0, percent(-1, 10))
        assertEquals(50, percent(Long.MAX_VALUE / 2, Long.MAX_VALUE - 1).coerceIn(49, 50))
    }

    @Test fun peerNames() {
        val names = mapOf("833179bec256f89d" to "mac", "ad47203ded0b" to "")
        assertEquals("mac", peerName("833179bec2", names))
        assertEquals("ad47203ded", peerName("ad47203ded", names))
        assertEquals("ffff", peerName("ffff", names))
        assertEquals("a device", peerName("", names))
    }

    @Test fun receivedListKeepsTwentyNewestFirstAndSurvivesOddText() {
        var list = emptyList<ReceivedFile>()
        for (i in 1..25) list = addReceived(list, ReceivedFile("f$i\twith\ttabs\nand line", "mac", i.toLong(), "content://x/$i", "text/plain", i.toLong()))
        assertEquals(MAX_RECEIVED, list.size)
        assertEquals(25L, list.first().atMs)
        val back = decodeReceived(encodeReceived(list))
        assertEquals(list, back)
        assertEquals(emptyList<ReceivedFile>(), decodeReceived(null))
        assertEquals(emptyList<ReceivedFile>(), decodeReceived("garbage\nalso\tbad"))
    }

    @Test fun saveMimePrefersTheExtension() {
        assertEquals("image/jpeg", saveMime("image/jpeg", "application/x-msdownload"))
        assertEquals("application/pdf", saveMime(null, "Application/PDF; charset=x"))
        assertEquals("application/octet-stream", saveMime(null, "not a type"))
        assertEquals("application/octet-stream", saveMime(null, null))
        assertEquals("application/octet-stream", saveMime(null, "../../x"))
    }

    @Test fun liveTransfersAndLabels() {
        val rows = listOf(
            TransferRow(1, true, "mac", "a", 10, 0, TransferPhase.Offered),
            TransferRow(2, false, "win", "b", 2_000_000, 1_000_000, TransferPhase.Transferring),
            TransferRow(3, false, "win", "c", 10, 10, TransferPhase.Done),
            TransferRow(4, true, "win", "d", 10, 2, TransferPhase.Failed),
        )
        val live = filesLive(FilesUi(transfers = rows))
        assertEquals(listOf(1L, 2L), live.map { it.id })
        assertEquals("To mac · waiting for it to take the file", transferLabel(rows[0]))
        assertEquals("From win · 1.0 MB of 2.0 MB", transferLabel(rows[1]))
    }

    @Test fun shareTargetsOncePerDevicePinnedThenLiveThenName() {
        val snap = Snapshot(
            "200::1",
            listOf(
                Network("home", "me", "200::1", NetworkState.Connected, null, listOf(
                    Device("b1", "bravo", "200::b", online = true, active = false),
                    Device("a1", "alpha", "200::a", online = false, active = false),
                    Device("c1", "charlie", "200::c", online = true, active = true),
                )),
                Network("work", "me", "200::2", NetworkState.Connected, null, listOf(
                    Device("a1", "alpha", "200::a", online = true, active = true),
                    Device("d1", "\u202Edelta", "200::d", online = true, active = false),
                    Device("e1", "", "200::e", online = true, active = false),
                )),
            ),
        )
        val t = shareTargets(snap, pinned = setOf("d1"))
        assertEquals(listOf("d1", "a1", "c1", "b1", "e1"), t.map { it.nodeId })
        assertEquals("delta", t[0].name)
        assertTrue(t.first { it.nodeId == "a1" }.active)
        assertEquals("e1", t.last().name)
        assertTrue(shareTargets(Snapshot("", emptyList()), emptySet()).isEmpty())
    }

    @Test fun onlyOtherAppsContentUrisAreShareable() {
        val me = "dev.nestwork.android.dev"
        assertTrue(shareableUri("content", "com.google.android.apps.photos.contentprovider", me))
        assertTrue(shareableUri("CONTENT", "media", me))
        assertFalse(shareableUri("file", null, me))
        assertFalse(shareableUri("file", "", me))
        assertFalse(shareableUri("content", "$me.files", me))
        assertFalse(shareableUri("content", me, me))
        assertFalse(shareableUri("content", "DEV.NESTWORK.ANDROID.DEV.androidx-startup", me))
        assertFalse(shareableUri("content", "", me))
        assertFalse(shareableUri("content", null, me))
        assertFalse(shareableUri(null, "media", me))
        assertFalse(shareableUri("http", "example.com", me))
    }

    @Test fun shareSummaries() {
        assertEquals("Nothing to send", shareSummary(emptyList()))
        assertEquals("a.jpg", shareSummary(listOf("a.jpg")))
        assertEquals("a.jpg and 1 more", shareSummary(listOf("a.jpg", "b.jpg")))
        assertEquals("3 files", shareSummary(listOf("a", "b", "c")))
    }
}
