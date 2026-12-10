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
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class HomeStateTest {
    private fun dev(id: String, name: String, online: Boolean = true) = Device(id, name, "200::$id", online)
    private fun net(vararg d: Device, myName: String = "phone") =
        Network("home", myName, "200::1", NetworkState.Connected, null, d.toList())

    @Test
    fun noNetworksIsNoNetworkWithMyAddress() {
        assertEquals(HomeState.NoNetwork("200::9"), homeState(Snapshot("200::9", emptyList())))
    }

    @Test
    fun emptyAddressBeforeStartIsKept() {
        assertEquals(HomeState.NoNetwork(""), homeState(Snapshot("", emptyList())))
    }

    @Test
    fun networkWithNoDevicesIsReady() {
        val s = homeState(Snapshot("200::1", listOf(net()))) as HomeState.Ready
        assertEquals(emptyList<DeviceRow>(), s.networks.single().devices)
    }

    @Test
    fun onlineFirstThenNameIgnoringCaseThenId() {
        val s = homeState(
            Snapshot(
                "200::1",
                listOf(net(dev("c", "zeta"), dev("b", "Alpha", online = false), dev("a", "beta"), dev("d", "Beta"))),
            ),
        ) as HomeState.Ready
        assertEquals(listOf("a", "d", "c", "b"), s.networks.single().devices.map { it.key })
    }

    @Test
    fun blankHostnameShowsStartOfEndpointId() {
        val s = homeState(Snapshot("200::1", listOf(net(dev("0123456789abcdef", "  "))))) as HomeState.Ready
        assertEquals("01234567", s.networks.single().devices.single().name)
    }

    @Test
    fun blankOwnHostnameShowsThisDevice() {
        val s = homeState(Snapshot("200::1", listOf(net(myName = "")))) as HomeState.Ready
        assertEquals("This device", s.networks.single().myName)
    }

    @Test
    fun startFailsThenRetrySucceeds() = runTest {
        var starts = 0
        val retry = MutableSharedFlow<Unit>(extraBufferCapacity = 1)
        val seen = mutableListOf<HomeState>()
        val job = launch {
            homeFlow(
                start = { if (starts++ == 0) error("boom") },
                status = { Snapshot("200::9", emptyList()) },
                retry = retry,
                describe = { it.message ?: "?" },
                pollMs = 1_000,
            ).toList(seen)
        }
        runCurrent()
        assertEquals(listOf<HomeState>(HomeState.Failed("boom")), seen)
        retry.tryEmit(Unit)
        runCurrent()
        assertEquals(listOf(HomeState.Failed("boom"), HomeState.Starting, HomeState.NoNetwork("200::9")), seen)
        job.cancel()
    }

    @Test
    fun startCalledAgainAfterRetryIsHarmless() = runTest {
        // A second start() is ray-mobile's documented no-op; the flow just calls it again.
        var starts = 0
        val retry = MutableSharedFlow<Unit>(extraBufferCapacity = 1)
        var statusCalls = 0
        val seen = mutableListOf<HomeState>()
        val job = launch {
            homeFlow(
                start = { starts++ },
                status = { if (statusCalls++ == 0) error("timeout") else Snapshot("", emptyList()) },
                retry = retry,
                describe = { it.message ?: "?" },
                pollMs = 1_000,
            ).toList(seen)
        }
        runCurrent()
        retry.tryEmit(Unit)
        runCurrent()
        assertEquals(2, starts)
        assertEquals(HomeState.NoNetwork(""), seen.last())
        job.cancel()
    }

    @Test
    fun pollsEveryInterval() = runTest {
        var calls = 0
        val seen = mutableListOf<HomeState>()
        val job = launch {
            homeFlow(
                start = {},
                status = { calls++; Snapshot("200::$calls", emptyList()) },
                retry = MutableSharedFlow(),
                describe = { "?" },
                pollMs = 1_000,
            ).toList(seen)
        }
        runCurrent()
        advanceTimeBy(2_500)
        runCurrent()
        assertEquals(3, calls)
        assertEquals(HomeState.NoNetwork("200::3"), seen.last())
        job.cancel()
    }

    @Test
    fun missingNativeLibraryShowsFailedNotCrash() = runTest {
        val seen = mutableListOf<HomeState>()
        val job = launch {
            homeFlow(
                start = { throw UnsatisfiedLinkError("dlopen failed") },
                status = { Snapshot("", emptyList()) },
                retry = MutableSharedFlow(),
                describe = { if (it is UnsatisfiedLinkError) "no lib" else "?" },
                pollMs = 1_000,
            ).toList(seen)
        }
        runCurrent()
        assertEquals(listOf<HomeState>(HomeState.Failed("no lib")), seen)
        job.cancel()
    }
}
