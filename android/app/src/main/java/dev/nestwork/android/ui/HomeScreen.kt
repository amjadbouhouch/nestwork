package dev.nestwork.android.ui

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.pm.PackageManager
import android.net.VpnService
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.core.content.ContextCompat
import dev.nestwork.android.core.Prefs
import dev.nestwork.android.vpn.NestVpnService
import dev.nestwork.android.vpn.Phase
import dev.nestwork.android.vpn.TunnelStatus
import dev.nestwork.android.vpn.phaseLabel
import kotlinx.coroutines.flow.MutableStateFlow
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.ui.res.painterResource
import dev.nestwork.android.R
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.nestwork.android.core.NetworkState

@Composable
fun HomeRoute(
    connectRequest: MutableStateFlow<Boolean>,
    filesRequest: MutableStateFlow<Boolean>,
    vm: HomeViewModel = viewModel(),
) {
    val tunnel by vm.tunnel.collectAsStateWithLifecycle()
    val state by vm.state.collectAsStateWithLifecycle()
    val join by vm.join.collectAsStateWithLifecycle()
    val query by vm.query.collectAsStateWithLifecycle()
    val checks by vm.checks.collectAsStateWithLifecycle()
    val connect = rememberConnect(onDenied = vm::vpnConsentDenied)
    val ctx = LocalContext.current

    val wantsConnect by connectRequest.collectAsStateWithLifecycle()
    LaunchedEffect(wantsConnect) {
        if (wantsConnect) {
            connectRequest.value = false
            if (tunnel.phase == Phase.Disconnected) connect()
        }
    }

    var showFiles by rememberSaveable { mutableStateOf(false) }
    val wantsFiles by filesRequest.collectAsStateWithLifecycle()
    LaunchedEffect(wantsFiles) {
        if (wantsFiles) {
            filesRequest.value = false
            showFiles = true
        }
    }
    if (showFiles) {
        BackHandler { showFiles = false }
        FilesScreen(connected = tunnel.phase == Phase.Connected, onBack = { showFiles = false })
        return
    }

    // The open device page, by endpoint id and network; survives rotation.
    var openId by rememberSaveable { mutableStateOf<String?>(null) }
    var openNet by rememberSaveable { mutableStateOf<String?>(null) }
    // The device page keeps the last list while a poll fails, so it does not close under the user.
    var lastReady by remember { mutableStateOf<HomeState.Ready?>(null) }
    (state as? HomeState.Ready)?.let { lastReady = it }
    val ready = lastReady
    val id = openId
    val net = openNet
    if (id != null && net != null && tunnel.phase == Phase.Connected && ready != null) {
        BackHandler { openId = null }
        DeviceScreen(
            device = ready.find(id, net),
            check = checks[id],
            onBack = { openId = null },
            onPin = { vm.togglePin(id) },
            onCheck = { vm.check(id) },
        )
        return
    }

    HomeScreen(
        tunnel = tunnel,
        state = state,
        join = join,
        query = query,
        onQuery = vm::setQuery,
        onConnect = connect,
        onDisconnect = { NestVpnService.disconnect(ctx) },
        onRetry = vm::retry,
        onJoin = vm::join,
        onOpen = { d -> openId = d.nodeId; openNet = d.network },
        onFiles = { showFiles = true },
    )
}

/**
 * Connect as the user asked: notification permission (Android 13+, asked once, optional),
 * then the system's VPN consent when this app does not hold the VPN yet, then the service.
 */
@Composable
private fun rememberConnect(onDenied: () -> Unit): () -> Unit {
    val ctx = LocalContext.current
    val consent = rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) { r ->
        if (r.resultCode == Activity.RESULT_OK) NestVpnService.connect(ctx) else onDenied()
    }
    val vpnStep = {
        val ask = VpnService.prepare(ctx)
        if (ask == null) NestVpnService.connect(ctx) else consent.launch(ask)
    }
    val notifications = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { vpnStep() }
    return remember(ctx) {
        {
            val askNotifications = Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED &&
                !askedNotifications(ctx)
            if (askNotifications) {
                markAskedNotifications(ctx)
                notifications.launch(Manifest.permission.POST_NOTIFICATIONS)
            } else {
                vpnStep()
            }
        }
    }
}

private fun askedNotifications(ctx: Context) = Prefs.of(ctx).getBoolean("asked_notifications", false)

private fun markAskedNotifications(ctx: Context) = Prefs.of(ctx).edit().putBoolean("asked_notifications", true).apply()

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HomeScreen(
    tunnel: TunnelStatus,
    state: HomeState,
    join: JoinUi,
    query: String,
    onQuery: (String) -> Unit,
    onConnect: () -> Unit,
    onDisconnect: () -> Unit,
    onRetry: () -> Unit,
    onJoin: (String) -> Unit,
    onOpen: (DeviceRow) -> Unit,
    onFiles: () -> Unit,
) {
    Scaffold(
        topBar = {
            TopAppBar(
                title = {
                    Column {
                        Text("Nestwork", style = MaterialTheme.typography.titleLarge)
                        Text(
                            phaseLabel(tunnel.phase),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                actions = {
                    IconButton(onClick = onFiles) {
                        Icon(painterResource(R.drawable.ic_files), contentDescription = "Files")
                    }
                    Switch(
                        checked = tunnel.phase.isOn,
                        enabled = tunnel.phase != Phase.Disconnecting,
                        onCheckedChange = { on -> if (on) onConnect() else onDisconnect() },
                        modifier = Modifier.padding(end = 12.dp).semantics { contentDescription = "Connected" },
                    )
                },
            )
        },
    ) { pad ->
        Box(Modifier.fillMaxSize().padding(pad)) {
            if (tunnel.phase != Phase.Connected) {
                NotConnected(tunnel, onConnect)
            } else {
                when (state) {
                    HomeState.Starting -> Centered { CircularProgressIndicator() }
                    is HomeState.Failed -> Centered {
                        Text("Could not read the network", style = MaterialTheme.typography.titleLarge)
                        Spacer(Modifier.height(8.dp))
                        Text(state.message, textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.onSurfaceVariant)
                        Spacer(Modifier.height(24.dp))
                        Button(onClick = onRetry) { Text("Retry") }
                    }
                    is HomeState.NoNetwork -> JoinNetwork(state.myIpv6, join, onJoin)
                    is HomeState.Ready -> Networks(state, query, onQuery, onOpen)
                }
            }
        }
    }
}

@Composable
private fun NotConnected(tunnel: TunnelStatus, onConnect: () -> Unit) {
    Centered {
        Text("Not connected", style = MaterialTheme.typography.titleLarge)
        Spacer(Modifier.height(8.dp))
        Text(
            "Connect to reach your other devices.",
            textAlign = TextAlign.Center,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        tunnel.error?.let {
            Spacer(Modifier.height(12.dp))
            Text(it, textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.error)
        }
        Spacer(Modifier.height(24.dp))
        when (tunnel.phase) {
            Phase.Disconnected -> Button(onClick = onConnect, modifier = Modifier.fillMaxWidth(0.7f)) { Text("Connect") }
            else -> CircularProgressIndicator()
        }
    }
}

@Composable
private fun JoinNetwork(myIpv6: String, join: JoinUi, onJoin: (String) -> Unit) {
    var code by rememberSaveable { mutableStateOf("") }
    Centered {
        Text("Join a network", style = MaterialTheme.typography.titleLarge)
        Spacer(Modifier.height(8.dp))
        Text(
            "On a computer with Nestwork, open Add a device and create an invite code. Paste it here.",
            textAlign = TextAlign.Center,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Spacer(Modifier.height(20.dp))
        OutlinedTextField(
            value = code,
            onValueChange = { code = it },
            label = { Text("Invite code") },
            singleLine = true,
            enabled = join != JoinUi.Joining,
            keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, keyboardType = KeyboardType.Password, imeAction = ImeAction.Go),
            keyboardActions = KeyboardActions(onGo = { onJoin(code) }),
            modifier = Modifier.fillMaxWidth(),
        )
        Spacer(Modifier.height(12.dp))
        when (join) {
            JoinUi.Joining -> CircularProgressIndicator()
            else -> Button(onClick = { onJoin(code) }, enabled = code.isNotBlank(), modifier = Modifier.fillMaxWidth()) { Text("Join") }
        }
        when (join) {
            is JoinUi.Error -> {
                Spacer(Modifier.height(12.dp))
                Text(join.message, textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.error)
            }
            is JoinUi.Pending -> {
                Spacer(Modifier.height(12.dp))
                Text(
                    "Asked to join \u201c${join.network}\u201d. A coordinator of that network must accept this phone.",
                    textAlign = TextAlign.Center,
                )
            }
            else -> Unit
        }
        if (myIpv6.isNotEmpty()) {
            Spacer(Modifier.height(24.dp))
            Text("This phone", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
            Mono(myIpv6)
        }
    }
}

@Composable
private fun Networks(state: HomeState.Ready, query: String, onQuery: (String) -> Unit, onOpen: (DeviceRow) -> Unit) {
    LazyColumn(contentPadding = PaddingValues(bottom = 24.dp)) {
        item(key = "search") {
            OutlinedTextField(
                value = query,
                onValueChange = onQuery,
                placeholder = { Text("Search") },
                leadingIcon = { Icon(Icons.Filled.Search, contentDescription = null) },
                singleLine = true,
                shape = RoundedCornerShape(28.dp),
                modifier = Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp),
            )
        }
        if (state.pinned.isNotEmpty()) {
            item(key = "pinned") { SectionHeader("Pinned", null) }
            items(state.pinned, key = { it.key }) { d ->
                DeviceLine(d.name, d.ipv6, d.online, d.active, Modifier.clickable { onOpen(d) })
                HorizontalDivider()
            }
        }
        state.networks.forEachIndexed { i, n ->
            item(key = "net:$i") {
                SectionHeader(
                    n.name,
                    when (n.state) {
                        NetworkState.Connected -> null
                        NetworkState.Connecting -> "Connecting…"
                        NetworkState.NotConnected -> n.reason?.let { "Not connected: $it" } ?: "Not connected"
                    },
                )
            }
            if (query.isBlank()) {
                item(key = "me:$i") {
                    DeviceLine(n.myName + " (this device)", n.myIpv6, online = n.state == NetworkState.Connected, active = n.state == NetworkState.Connected)
                    HorizontalDivider()
                }
            }
            items(n.devices, key = { it.key }) { d ->
                DeviceLine(d.name, d.ipv6, d.online, d.active, Modifier.clickable { onOpen(d) })
                HorizontalDivider()
            }
        }
    }
}

@Composable
private fun SectionHeader(title: String, subtitle: String?) {
    Column(Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 20.dp, bottom = 8.dp)) {
        Text(title, style = MaterialTheme.typography.titleLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
        subtitle?.let {
            Text(it, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

@Composable
private fun DeviceLine(name: String, ipv6: String, online: Boolean, active: Boolean, modifier: Modifier = Modifier) {
    Row(modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        StatusDot(online, active)
        Spacer(Modifier.width(14.dp))
        Column {
            Text(name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Mono(ipv6)
        }
    }
}

@Composable
internal fun Mono(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.bodyMedium,
        fontFamily = FontFamily.Monospace,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
    )
}

@Composable
internal fun Centered(content: @Composable () -> Unit) {
    // Scrolls, and stays above the keyboard, so a field's button is never hidden under it.
    Column(
        Modifier.fillMaxSize().imePadding().verticalScroll(rememberScrollState()).padding(32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) { content() }
}
