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
import dev.nestwork.android.files.FileReceiver
import java.net.Inet4Address
import java.net.Inet6Address
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/**
 * The VPN: brings Rayfish up on a tunnel and takes it offline again.
 *
 * Not exported: only the system (it holds BIND_VPN_SERVICE) and this app start or bind it.
 * Connect, Disconnect and a tunnel rebuild are operations run one at a time under [ops], so a
 * Disconnect sent while a Connect runs takes effect once that Connect has finished. The service
 * stops itself only for the latest start command ([stopSelf] with its id), so a Connect queued
 * behind a Disconnect is never dropped. Logs carry no codes, keys or peer names.
 */
class NestVpnService : VpnService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val ops = Mutex()
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    /** What the live interface was built with; a change of it (DNS found, IPv6 gained) rebuilds it. */
    private var plan: TunnelPlan? = null

    /** Receives files while connected (slice AF); null while not. */
    private var receiver: FileReceiver? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_DISCONNECT -> disconnect(startId)
            // File notification actions. Never a reason to connect; while disconnected they
            // have nothing to act on, and the service stops again unless it is running.
            ACTION_ACCEPT_OFFER, ACTION_DECLINE_OFFER, ACTION_CANCEL_TRANSFER -> {
                val id = intent.getLongExtra(EXTRA_ID, -1)
                val r = receiver
                if (r != null && id >= 0) {
                    when (intent.action) {
                        ACTION_ACCEPT_OFFER -> r.accept(id)
                        ACTION_DECLINE_OFFER -> r.decline(id)
                        else -> r.cancelTransfer(id)
                    }
                } else if (Tunnel.status.value.phase == Phase.Disconnected) {
                    stopSelf(startId)
                }
            }
            // ACTION_CONNECT, the system's always-on start (SERVICE_INTERFACE), or a sticky
            // restart after the process died (null intent): connect if the user wants it.
            else -> if (intent != null || Prefs.wantConnected(this)) connect(startId) else stopSelf(startId)
        }
        return START_STICKY
    }

    private fun connect(startId: Int) {
        // A foreground start must call startForeground() at once, whatever happens next.
        goForeground(if (Tunnel.status.value.phase.isOn) Tunnel.status.value.phase else Phase.Connecting)
        Prefs.setWantConnected(this, true)
        if (Tunnel.status.value.phase == Phase.Disconnected) Tunnel.set(TunnelStatus(Phase.Connecting))
        scope.launch {
            ops.withLock {
                if (plan != null) {
                    // Already up (connect twice): nothing to do.
                    Tunnel.set(TunnelStatus(Phase.Connected))
                    goForeground(Phase.Connected)
                    return@withLock
                }
                Tunnel.set(TunnelStatus(Phase.Connecting))
                goForeground(Phase.Connecting)
                try {
                    bringUp()
                    Tunnel.set(TunnelStatus(Phase.Connected))
                    goForeground(Phase.Connected)
                    watchNetworks()
                    receiver = FileReceiver(this@NestVpnService).also { it.start() }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    Log.w(TAG, "connect failed: ${e.javaClass.simpleName}")
                    val reason = (e as? RayFailure)?.message ?: "Could not connect (${e.javaClass.simpleName})."
                    takeDown()
                    Prefs.setWantConnected(this@NestVpnService, false)
                    Tunnel.set(TunnelStatus(Phase.Disconnected, reason))
                    stopForeground(STOP_FOREGROUND_REMOVE)
                    stopSelf(startId)
                }
            }
        }
    }

    private suspend fun bringUp() {
        Ray.call(this, Ray.START_TIMEOUT_MS) { it.start() }
        val meshIpv6 = Ray.call(this) { it.status().ipv6 }
        val upstreams = dnsUpstreams(underlayDnsServers())
        if (upstreams.isNotEmpty()) Ray.call(this) { it.setDnsUpstreams(upstreams) }
        attach(tunnelPlan(meshIpv6, upstreams, underlayHasGlobalIpv6()))
    }

    /** Builds the interface for [p] and hands it to Rayfish; [plan] is set once Rayfish owns it. */
    private suspend fun attach(p: TunnelPlan) {
        val pfd = buildInterface(p)
            ?: throw RayFailure("Android did not give Nestwork the VPN. Open Nestwork and connect from there.")
        // From here the Rust side owns the fd and closes it on every path (ray-mobile `up`).
        val fd = pfd.detachFd()
        Ray.call(this) { it.up(fd) }
        plan = p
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

    /** Rayfish offline (Node.stop also closes the tunnel fd). Bounded; never throws. */
    private suspend fun takeDown() {
        unwatchNetworks()
        receiver?.stop()
        receiver = null
        plan = null
        try {
            Ray.call(this, Ray.STOP_TIMEOUT_MS) { it.stop() }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Log.w(TAG, "stop failed: ${e.javaClass.simpleName}")
        }
    }

    /** [startId] null: not from a start command (revoke); stop whatever the latest start was. */
    private fun disconnect(startId: Int?) {
        Prefs.setWantConnected(this, false)
        if (Tunnel.status.value.phase != Phase.Disconnected) Tunnel.set(TunnelStatus(Phase.Disconnecting))
        goForeground(Phase.Disconnecting)
        scope.launch {
            ops.withLock {
                takeDown()
                Tunnel.set(TunnelStatus(Phase.Disconnected))
                stopForeground(STOP_FOREGROUND_REMOVE)
                Notifications.showDisconnected(this@NestVpnService)
                if (startId == null) stopSelf() else stopSelf(startId)
            }
        }
    }

    /** The user turned the VPN off in Settings, or another VPN took the slot. */
    override fun onRevoke() {
        disconnect(null)
    }

    override fun onDestroy() {
        unwatchNetworks()
        receiver?.stop()
        receiver = null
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

    /**
     * Called on a ConnectivityManager thread. Tells Rayfish, updates the DNS upstreams, and
     * rebuilds the interface when its plan changed (e.g. connected with no network, so no Magic
     * DNS, and now there is one): a new interface replaces the old one, and Rayfish moves to it.
     */
    private fun changed() {
        scope.launch {
            ops.withLock {
                val current = plan ?: return@withLock
                try {
                    val upstreams = dnsUpstreams(underlayDnsServers())
                    if (upstreams.isNotEmpty()) Ray.call(this@NestVpnService) { it.setDnsUpstreams(upstreams) }
                    Ray.call(this@NestVpnService) { it.networkChanged() }
                    val next = tunnelPlan(current.address, upstreams, underlayHasGlobalIpv6())
                    if (next != current) {
                        Ray.call(this@NestVpnService) { it.down() }
                        plan = null
                        attach(next)
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    Log.w(TAG, "network change not applied: ${e.javaClass.simpleName}")
                    if (plan == null) {
                        // The old interface is gone and no new one came up: say so.
                        takeDown()
                        Prefs.setWantConnected(this@NestVpnService, false)
                        Tunnel.set(TunnelStatus(Phase.Disconnected, "Lost the VPN after a network change. Connect again."))
                        stopForeground(STOP_FOREGROUND_REMOVE)
                        Notifications.showDisconnected(this@NestVpnService)
                    }
                }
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
        const val ACTION_ACCEPT_OFFER = "dev.nestwork.android.ACCEPT_OFFER"
        const val ACTION_DECLINE_OFFER = "dev.nestwork.android.DECLINE_OFFER"
        const val ACTION_CANCEL_TRANSFER = "dev.nestwork.android.CANCEL_TRANSFER"
        const val EXTRA_ID = "id"

        /** Starts a connect. The caller has checked [VpnService.prepare] returned null. */
        fun connect(context: Context) {
            context.startForegroundService(Intent(context, NestVpnService::class.java).setAction(ACTION_CONNECT))
        }

        fun disconnect(context: Context) {
            context.startService(Intent(context, NestVpnService::class.java).setAction(ACTION_DISCONNECT))
        }
    }
}
