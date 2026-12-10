package dev.nestwork.android.vpn

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

class TunnelPlanTest {
    @Test
    fun meshRouteAndMagicDnsWithUpstreams() {
        val p = tunnelPlan("2b6::1", listOf("192.168.1.1"), underlayHasIpv6 = true)
        assertEquals("2b6::1", p.address)
        assertEquals(listOf(Route("200::", 7)), p.routes)
        assertEquals("200::53", p.dnsServer)
        assertEquals("ray", p.searchDomain)
        assertEquals(1500, p.mtu)
    }

    @Test
    fun noUpstreamsMeansNoMagicDnsSoOtherLookupsKeepWorking() {
        val p = tunnelPlan("2b6::1", emptyList(), underlayHasIpv6 = true)
        assertNull(p.dnsServer)
        assertNull(p.searchDomain)
    }

    @Test
    fun ipv4OnlyUnderlayAddsTheTwoProbeRoutes() {
        val p = tunnelPlan("2b6::1", listOf("1.1.1.1"), underlayHasIpv6 = false)
        assertEquals(
            listOf(Route("200::", 7), Route("2001:4860:4860::8888", 128), Route("2000::", 128)),
            p.routes,
        )
    }

    @Test
    fun blankMeshAddressIsRefused() {
        assertThrows(IllegalArgumentException::class.java) { tunnelPlan(" ", emptyList(), true) }
    }

    @Test
    fun upstreamsKeepOrderDropRepeatsAndNonIpv4() {
        assertEquals(
            listOf("10.0.0.1", "8.8.8.8"),
            dnsUpstreams(listOf(" 10.0.0.1", "fe80::1%wlan0", "8.8.8.8", "10.0.0.1", "", "256.1.1.1", "1.2.3", "a.b.c.d")),
        )
    }

    @Test
    fun noServersNoUpstreams() {
        assertEquals(emptyList<String>(), dnsUpstreams(emptyList()))
    }

    @Test
    fun labels() {
        assertEquals("Connected", phaseLabel(Phase.Connected))
        assertEquals("Not connected", phaseLabel(Phase.Disconnected))
    }
}
