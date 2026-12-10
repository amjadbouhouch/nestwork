package dev.nestwork.android.core

import uniffi.ray_mobile.NetworkConnState
import uniffi.ray_mobile.PeerConnState
import uniffi.ray_mobile.Status

/** Plain copies of what the UI reads from Rayfish's `Status`, so UI logic is testable on the JVM. */
data class Snapshot(val myIpv6: String, val networks: List<Network>)

data class Network(
    val name: String,
    val myName: String,
    val myIpv6: String,
    val state: NetworkState,
    val reason: String?,
    val devices: List<Device>,
)

enum class NetworkState { Connected, Connecting, NotConnected }

/**
 * One peer. [online] is false only when Rayfish saw a reach attempt fail (`Offline`): an idle
 * peer is reachable. [active] = a live link right now.
 */
data class Device(val nodeId: String, val name: String, val ipv6: String, val online: Boolean, val active: Boolean = false)

fun Status.toSnapshot(): Snapshot = Snapshot(
    myIpv6 = ipv6,
    networks = networks.map { n ->
        Network(
            name = n.name,
            myName = n.hostname,
            myIpv6 = n.ipv6,
            state = when (n.state) {
                NetworkConnState.CONNECTED -> NetworkState.Connected
                NetworkConnState.CONNECTING -> NetworkState.Connecting
                NetworkConnState.NOT_CONNECTED -> NetworkState.NotConnected
            },
            reason = n.reason,
            devices = n.peers.map { p ->
                Device(
                    nodeId = p.nodeId,
                    name = p.hostname,
                    ipv6 = p.ipv6,
                    online = p.state != PeerConnState.OFFLINE,
                    active = p.state == PeerConnState.ACTIVE,
                )
            },
        )
    },
)
