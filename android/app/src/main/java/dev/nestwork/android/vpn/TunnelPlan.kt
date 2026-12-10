package dev.nestwork.android.vpn

/**
 * What the VPN interface gets (docs/android-plan.md A1). Pure: tested on the JVM.
 *
 * Facts it encodes (Rayfish v0.5.21, `android/.../RayfishVpnService.kt:419-472`):
 * - the mesh is IPv6 only: this node's /128, route 200::/7, MTU 1500 (rayfish::tun::TUN_MTU);
 * - Magic DNS answers at 200::53 for `*.ray` and forwards the rest to the upstreams the app
 *   sets, so it is used only when there is at least one upstream (else every lookup but
 *   `.ray` would fail);
 * - without IPv6 on the underlying network, Android's resolver and Chrome see no IPv6 and skip
 *   AAAA lookups, so `.ray` names never resolve: two /128 probe routes into the tunnel fix that.
 */
data class TunnelPlan(
    val address: String,
    val routes: List<Route>,
    val dnsServer: String?,
    val searchDomain: String?,
    val mtu: Int,
)

data class Route(val address: String, val prefix: Int)

const val MAGIC_DNS = "200::53"
const val MESH_MTU = 1500
val MESH_ROUTE = Route("200::", 7)
val IPV6_PROBE_ROUTES = listOf(
    Route("2001:4860:4860::8888", 128), // Chromium's IPv6 probe target
    Route("2000::", 128), // bionic/DnsResolver have_ipv6() probe target
)

/**
 * Apps known to break behind any VPN (local casting and device discovery): kept out of it.
 * A list of package names (facts, the same ones Rayfish's app found), not code.
 */
val BYPASS_APPS = listOf(
    "com.google.android.projection.gearhead", // Android Auto
    "com.google.android.apps.chromecast.app", // Google Home / Chromecast
    "com.google.android.apps.messaging", // RCS messaging
    "com.gopro.smarty",
    "com.sonos.acr",
    "com.sonos.acr2",
)

fun tunnelPlan(meshIpv6: String, upstreams: List<String>, underlayHasIpv6: Boolean): TunnelPlan {
    require(meshIpv6.isNotBlank()) { "no mesh address" }
    val magic = upstreams.isNotEmpty()
    return TunnelPlan(
        address = meshIpv6,
        routes = listOf(MESH_ROUTE) + if (underlayHasIpv6) emptyList() else IPV6_PROBE_ROUTES,
        dnsServer = if (magic) MAGIC_DNS else null,
        searchDomain = if (magic) "ray" else null,
        mtu = MESH_MTU,
    )
}

/**
 * DNS upstreams for Magic DNS from the underlying networks' servers (IPv4 text form only:
 * ray-mobile's `set_dns_upstreams` reads a bare IPv4 as `ip:53`). Keeps order, drops repeats,
 * blanks and anything that is not a dotted IPv4.
 */
fun dnsUpstreams(servers: List<String>): List<String> =
    servers.map { it.trim() }.filter(::isIpv4).distinct()

private fun isIpv4(s: String): Boolean {
    val parts = s.split('.')
    return parts.size == 4 && parts.all { p -> p.isNotEmpty() && p.length <= 3 && p.all(Char::isDigit) && p.toInt() <= 255 }
}
