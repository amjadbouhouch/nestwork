package dev.nestwork.android.vpn

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.VpnService
import android.os.Build
import android.system.OsConstants
import android.util.Log
import dev.nestwork.android.core.Prefs
import dev.nestwork.android.core.Ray
import dev.nestwork.android.core.RayFailure
import java.net.Inet4Address
import java.net.Inet6Address
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/**
 * The VPN: brings Rayfish up on a tunnel and takes it offline again.
 *
 * Not exported: only the system (it holds BIND_VPN_SERVICE) and this app start or bind it.
 * Every Rayfish call goes through [Ray] (one thread, in order), so a Disconnect sent while a
 * Connect runs takes effect right after it. Logs carry no codes, keys or peer names.
 */
class NestVpnService : VpnService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_DISCONNECT -> disconnect()
            // ACTION_CONNECT, the system's always-on start (SERVICE_INTERFACE), or a sticky
            // restart after the process died (null intent): connect if the user wants it.
            else -> if (intent != null || Prefs.wantConnected(this)) connect() else stopSelf(startId)
        }
        return START_STICKY
    }

    private fun connect() {
        val phase = Tunnel.status.value.phase
        // A foreground start must call startForeground() even when nothing else happens.
        goForeground(if (phase == Phase.Connected) Phase.Connected else Phase.Connecting)
        if (phase == Phase.Connected || phase == Phase.Connecting) return
        Prefs.setWantConnected(this, true)
        Tunnel.set(TunnelStatus(Phase.Connecting))
        scope.launch {
            try {
                bringUp()
                Tunnel.set(TunnelStatus(Phase.Connected))
                goForeground(Phase.Connected)
                watchNetworks()
            } catch (e: Exception) {
                val reason = (e as? RayFailure)?.message ?: "Could not connect (${e.javaClass.simpleName})."
                Log.w(TAG, "connect failed: ${e.javaClass.simpleName}")
                runCatching { Ray.call(this@NestVpnService, Ray.STOP_TIMEOUT_MS) { it.stop() } }
                Prefs.setWantConnected(this@NestVpnService, false)
                Tunnel.set(TunnelStatus(Phase.Disconnected, reason))
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
            }
        }
    }

    private suspend fun bringUp() {
        Ray.call(this, Ray.START_TIMEOUT_MS) { it.start() }
        val meshIpv6 = Ray.call(this) { it.status().ipv6 }
        val upstreams = dnsUpstreams(underlayDnsServers())
        if (upstreams.isNotEmpty()) Ray.call(this) { it.setDnsUpstreams(upstreams) }
        val plan = tunnelPlan(meshIpv6, upstreams, underlayHasGlobalIpv6())
        val pfd = buildInterface(plan)
            ?: throw RayFailure("Android did not give Nestwork the VPN. Open Nestwork and connect from there.")
        // From here the Rust side owns the fd and closes it on every path (ray-mobile `up`).
        val fd = pfd.detachFd()
        Ray.call(this) { it.up(fd) }
    }

    private fun buildInterface(plan: TunnelPlan) = try {
        val b = Builder()
            .setSession("Nestwork")
            .setMtu(plan.mtu)
            .addAddress(plan.address, 128)
            // Load-bearing: a VPN that names no IPv4 address, route or DNS server blocks IPv4
            // for every app. The mesh has none, so allow it explicitly.
            .allowFamily(OsConstants.AF_INET)
        for (r in plan.routes) b.addRoute(r.address, r.prefix)
        plan.dnsServer?.let { b.addDnsServer(it) }
        plan.searchDomain?.let { b.addSearchDomain(it) }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) b.setMetered(false)
        // Our own sockets (the Rayfish core) must never loop through the tunnel.
        b.addDisallowedApplication(packageName)
        for (pkg in BYPASS_APPS) {
            try {
                b.addDisallowedApplication(pkg)
            } catch (_: PackageManager.NameNotFoundException) {
            }
        }
        b.establish()
    } catch (e: Exception) {
        Log.w(TAG, "VPN interface not built: ${e.javaClass.simpleName}")
        null
    }

    private fun disconnect() {
        Prefs.setWantConnected(this, false)
        val wasUp = Tunnel.status.value.phase != Phase.Disconnected
        if (wasUp) Tunnel.set(TunnelStatus(Phase.Disconnecting))
        goForeground(Phase.Disconnecting)
        scope.launch {
            unwatchNetworks()
            runCatching { Ray.call(this@NestVpnService, Ray.STOP_TIMEOUT_MS) { it.stop() } }
            Tunnel.set(TunnelStatus(Phase.Disconnected))
            stopForeground(STOP_FOREGROUND_REMOVE)
            Notifications.showDisconnected(this@NestVpnService)
            stopSelf()
        }
    }

    /** The user turned the VPN off in Settings, or another VPN took the slot. */
    override fun onRevoke() {
        disconnect()
    }

    override fun onDestroy() {
        unwatchNetworks()
        scope.cancel()
        super.onDestroy()
    }

    private fun goForeground(phase: Phase) {
        val n = Notifications.build(this, phase)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(Notifications.ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(Notifications.ID, n)
        }
    }

    /** Android hides route changes from apps, so the core learns of a new network from us. */
    private fun watchNetworks() {
        if (networkCallback != null) return
        val cm = getSystemService(ConnectivityManager::class.java)
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) = changed()
            override fun onLinkPropertiesChanged(network: Network, lp: LinkProperties) = changed()
            override fun onLost(network: Network) = changed()
        }
        cm.registerDefaultNetworkCallback(cb)
        networkCallback = cb
    }

    private fun unwatchNetworks() {
        val cb = networkCallback ?: return
        networkCallback = null
        runCatching { getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(cb) }
    }

    /** Called on a ConnectivityManager thread; the work goes to the Rayfish thread, in order. */
    private fun changed() {
        scope.launch {
            if (Tunnel.status.value.phase != Phase.Connected) return@launch
            val upstreams = dnsUpstreams(underlayDnsServers())
            runCatching {
                if (upstreams.isNotEmpty()) Ray.call(this@NestVpnService) { it.setDnsUpstreams(upstreams) }
                Ray.call(this@NestVpnService) { it.networkChanged() }
            }
        }
    }

    /** Internet networks that are not a VPN (ours included). */
    private fun underlayLinks(): List<LinkProperties> {
        val cm = getSystemService(ConnectivityManager::class.java) ?: return emptyList()
        @Suppress("DEPRECATION") // allNetworks: the only way to list every network on API 26.
        return cm.allNetworks.mapNotNull { n ->
            val caps = cm.getNetworkCapabilities(n) ?: return@mapNotNull null
            if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) return@mapNotNull null
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) return@mapNotNull null
            cm.getLinkProperties(n)
        }
    }

    private fun underlayDnsServers(): List<String> =
        underlayLinks().flatMap { lp -> lp.dnsServers.filterIsInstance<Inet4Address>().mapNotNull { it.hostAddress } }

    /** A global IPv6 address to send from and an IPv6 default route to send on. */
    private fun underlayHasGlobalIpv6(): Boolean = underlayLinks().any { lp ->
        val global = lp.linkAddresses.any { la ->
            val a = la.address
            a is Inet6Address && !a.isLinkLocalAddress && !a.isLoopbackAddress && !a.isAnyLocalAddress &&
                !a.isMulticastAddress && !a.isSiteLocalAddress && (a.address[0].toInt() and 0xFE) != 0xFC
        }
        global && lp.routes.any { it.isDefaultRoute && it.destination.address is Inet6Address }
    }

    companion object {
        private const val TAG = "NestVpn"
        const val ACTION_CONNECT = "dev.nestwork.android.CONNECT"
        const val ACTION_DISCONNECT = "dev.nestwork.android.DISCONNECT"

        /** Starts a connect. The caller has checked [VpnService.prepare] returned null. */
        fun connect(context: Context) {
            context.startForegroundService(Intent(context, NestVpnService::class.java).setAction(ACTION_CONNECT))
        }

        fun disconnect(context: Context) {
            context.startService(Intent(context, NestVpnService::class.java).setAction(ACTION_DISCONNECT))
        }
    }
}
