package dev.nestwork.android.ui

import dev.nestwork.android.core.Device
import dev.nestwork.android.core.Network
import dev.nestwork.android.core.NetworkState
import dev.nestwork.android.core.Snapshot
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class HomeStateTest {
    private fun dev(id: String, name: String, online: Boolean = true) = Device(id, name, "200::$id", online)
    private fun net(vararg d: Device, myName: String = "phone", name: String = "home") =
        Network(name, myName, "200::1", NetworkState.Connected, null, d.toList())
    private fun ready(s: Snapshot, pins: Set<String> = emptySet(), q: String = "") = homeState(s, pins, q) as HomeState.Ready

    @Test
    fun noNetworksIsNoNetworkWithMyAddress() {
        assertEquals(HomeState.NoNetwork("200::9"), homeState(Snapshot("200::9", emptyList())))
    }

    @Test
    fun networkWithNoDevicesIsReady() {
        val s = ready(Snapshot("200::1", listOf(net())))
        assertEquals(emptyList<DeviceRow>(), s.networks.single().devices)
        assertEquals(emptyList<DeviceRow>(), s.pinned)
    }

    @Test
    fun onlineFirstThenNameIgnoringCaseThenId() {
        val s = ready(Snapshot("200::1", listOf(net(dev("c", "zeta"), dev("b", "Alpha", online = false), dev("a", "beta"), dev("d", "Beta")))))
        assertEquals(listOf("a", "d", "c", "b"), s.networks.single().devices.map { it.nodeId })
    }

    @Test
    fun manyDevicesKeepUniqueStableKeys() {
        val devices = (1..200).map { dev("id$it", "host$it", online = it % 3 != 0) }.toTypedArray()
        val rows = ready(Snapshot("200::1", listOf(net(*devices)))).networks.single().devices
        assertEquals(200, rows.size)
        assertEquals(200, rows.map { it.key }.toSet().size)
        assertEquals(rows, ready(Snapshot("200::1", listOf(net(*devices.reversedArray())))).networks.single().devices)
    }

    @Test
    fun blankHostnameShowsStartOfEndpointId() {
        val s = ready(Snapshot("200::1", listOf(net(dev("0123456789abcdef", "  ")))))
        assertEquals("01234567", s.networks.single().devices.single().name)
    }

    @Test
    fun blankOwnHostnameShowsThisDevice() {
        assertEquals("This device", ready(Snapshot("200::1", listOf(net(myName = "")))).networks.single().myName)
    }

    @Test
    fun pinnedDevicesMoveToPinnedOnceAcrossNetworks() {
        val mac = dev("m", "mac")
        val s = ready(
            Snapshot("200::1", listOf(net(mac, dev("w", "win"), name = "home"), net(mac, name = "work"))),
            pins = setOf("m"),
        )
        assertEquals(listOf("m"), s.pinned.map { it.nodeId })
        assertEquals("pin:m", s.pinned.single().key)
        assertEquals(listOf("w"), s.networks[0].devices.map { it.nodeId })
        assertEquals(emptyList<String>(), s.networks[1].devices.map { it.nodeId })
    }

    @Test
    fun pinOfAGoneDeviceShowsNothing() {
        assertEquals(emptyList<DeviceRow>(), ready(Snapshot("200::1", listOf(net(dev("a", "a")))), pins = setOf("gone")).pinned)
    }

    @Test
    fun searchMatchesNameAddressOrRayNameIgnoringCase() {
        val s = Snapshot("200::1", listOf(net(dev("a", "macbook"), dev("b", "desktop"), dev("c", "phone"))))
        assertEquals(listOf("a"), ready(s, q = "MAC").networks.single().devices.map { it.nodeId })
        assertEquals(listOf("b"), ready(s, q = "200::b").networks.single().devices.map { it.nodeId })
        assertEquals(listOf("c"), ready(s, q = "phone.home.ray").networks.single().devices.map { it.nodeId })
        assertEquals(emptyList<String>(), ready(s, q = "zzz").networks.single().devices.map { it.nodeId })
        assertEquals(3, ready(s, q = "   ").networks.single().devices.size)
    }

    @Test
    fun rayNameOnlyForValidLabels() {
        assertEquals("mac.home.ray", meshName("mac", "home"))
        assertNull(meshName("Mac", "home"))
        assertNull(meshName("-mac", "home"))
        assertNull(meshName("mac", "my net"))
        assertNull(meshName("", "home"))
        assertNull(meshName("a".repeat(64), "home"))
        assertEquals("${"a".repeat(63)}.home.ray", meshName("a".repeat(63), "home"))
    }

    @Test
    fun peerTextLosesControlAndInvisibleCharactersAndIsCapped() {
        assertEquals("evilgpj.exe", cleanName("evil‮gpj.exe"))
        assertEquals("ab", cleanName(" a\u0000​b\n"))
        assertEquals(63, cleanName("x".repeat(100)).length)
    }

    @Test
    fun findLooksInPinnedAndNetworks() {
        val s = ready(Snapshot("200::1", listOf(net(dev("a", "a"), dev("b", "b")))), pins = setOf("a"))
        assertEquals("a", s.find("a", "home")?.nodeId)
        assertEquals("b", s.find("b", "home")?.nodeId)
        assertNull(s.find("c", "home"))
    }

    @Test
    fun feedStatesMapToScreens() {
        assertEquals(HomeState.Starting, homeState(Feed.Starting))
        assertEquals(HomeState.Failed("x"), homeState(Feed.Failed("x")))
    }

    @Test
    fun startFailsThenRetrySucceeds() = runTest {
        var starts = 0
        val retry = MutableSharedFlow<Unit>(extraBufferCapacity = 1)
        val seen = mutableListOf<Feed>()
        val snap = Snapshot("200::9", emptyList())
        val job = launch {
            feedFlow({ if (starts++ == 0) error("boom") }, { snap }, retry, { it.message ?: "?" }, 1_000).toList(seen)
        }
        runCurrent()
        assertEquals(listOf<Feed>(Feed.Failed("boom")), seen)
        retry.tryEmit(Unit)
        runCurrent()
        assertEquals(listOf(Feed.Failed("boom"), Feed.Starting, Feed.Data(snap)), seen)
        job.cancel()
    }

    @Test
    fun failedStatusRetriesWithAnotherStart() = runTest {
        var starts = 0
        var statusCalls = 0
        val retry = MutableSharedFlow<Unit>(extraBufferCapacity = 1)
        val seen = mutableListOf<Feed>()
        val job = launch {
            feedFlow(
                { starts++ },
                { if (statusCalls++ == 0) error("timeout") else Snapshot("", emptyList()) },
                retry,
                { it.message ?: "?" },
                1_000,
            ).toList(seen)
        }
        runCurrent()
        retry.tryEmit(Unit)
        runCurrent()
        assertEquals(2, starts)
        assertEquals(Feed.Data(Snapshot("", emptyList())), seen.last())
        job.cancel()
    }

    @Test
    fun pollsEveryInterval() = runTest {
        var calls = 0
        val seen = mutableListOf<Feed>()
        val job = launch {
            feedFlow({}, { calls++; Snapshot("200::$calls", emptyList()) }, MutableSharedFlow(), { "?" }, 1_000).toList(seen)
        }
        runCurrent()
        advanceTimeBy(2_500)
        runCurrent()
        assertEquals(3, calls)
        assertEquals(Feed.Data(Snapshot("200::3", emptyList())), seen.last())
        job.cancel()
    }

    @Test
    fun missingNativeLibraryShowsFailedNotCrash() = runTest {
        val seen = mutableListOf<Feed>()
        val job = launch {
            feedFlow(
                { throw UnsatisfiedLinkError("dlopen failed") },
                { Snapshot("", emptyList()) },
                MutableSharedFlow(),
                { if (it is UnsatisfiedLinkError) "no lib" else "?" },
                1_000,
            ).toList(seen)
        }
        runCurrent()
        assertEquals(listOf<Feed>(Feed.Failed("no lib")), seen)
        job.cancel()
    }

    @Test
    fun networksThatCleanToTheSameNameKeepDistinctDeviceKeys() {
        val s = ready(Snapshot("200::1", listOf(net(dev("a", "a"), name = "home"), net(dev("a", "a"), name = "home\u200B"))))
        assertEquals(listOf("home", "home"), s.networks.map { it.name })
        val keys = s.networks.flatMap { n -> n.devices.map { it.key } }
        assertEquals(keys.size, keys.toSet().size)
        assertEquals("home", s.networks[1].devices.single().networkLabel)
    }

    @Test
    fun idleIsNotShownAsConnected() {
        assertEquals("Connected", statusLabel(online = true, active = true))
        assertEquals("Idle", statusLabel(online = true, active = false))
        assertEquals("Offline", statusLabel(online = false, active = false))
    }
}
