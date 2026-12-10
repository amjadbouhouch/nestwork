package dev.nestwork.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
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
fun HomeRoute(vm: HomeViewModel = viewModel()) {
    val state by vm.state.collectAsStateWithLifecycle()
    HomeScreen(state, onRetry = vm::retry)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HomeScreen(state: HomeState, onRetry: () -> Unit) {
    Scaffold(topBar = { TopAppBar(title = { Text("Nestwork") }) }) { pad ->
        Box(Modifier.fillMaxSize().padding(pad)) {
            when (state) {
                HomeState.Starting -> Centered {
                    CircularProgressIndicator()
                    Spacer(Modifier.height(16.dp))
                    Text("Starting…", style = MaterialTheme.typography.bodyLarge)
                }
                is HomeState.Failed -> Centered {
                    Text("Could not start", style = MaterialTheme.typography.titleLarge)
                    Spacer(Modifier.height(8.dp))
                    Text(state.message, textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.onSurfaceVariant)
                    Spacer(Modifier.height(24.dp))
                    Button(onClick = onRetry) { Text("Retry") }
                }
                is HomeState.NoNetwork -> Centered {
                    Text("Not on a network", style = MaterialTheme.typography.titleLarge)
                    Spacer(Modifier.height(8.dp))
                    Text(
                        "This phone has not joined a network yet.",
                        textAlign = TextAlign.Center,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    if (state.myIpv6.isNotEmpty()) {
                        Spacer(Modifier.height(16.dp))
                        Mono(state.myIpv6)
                    }
                }
                is HomeState.Ready -> Networks(state.networks)
            }
        }
    }
}

@Composable
private fun Networks(networks: List<NetworkRow>) {
    LazyColumn(contentPadding = PaddingValues(bottom = 24.dp)) {
        for (n in networks) {
            item(key = "net:" + n.name) {
                Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp)) {
                    Text(n.name, style = MaterialTheme.typography.titleLarge, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    Text(
                        when (n.state) {
                            NetworkState.Connected -> "Connected"
                            NetworkState.Connecting -> "Connecting…"
                            NetworkState.NotConnected -> n.reason?.let { "Not connected: $it" } ?: "Not connected"
                        },
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            item(key = "me:" + n.name) {
                DeviceLine(name = n.myName + " (this device)", ipv6 = n.myIpv6, online = n.state == NetworkState.Connected)
                HorizontalDivider()
            }
            items(n.devices, key = { "dev:" + n.name + ":" + it.key }) { d ->
                DeviceLine(d.name, d.ipv6, d.online)
                HorizontalDivider()
            }
        }
    }
}

@Composable
private fun DeviceLine(name: String, ipv6: String, online: Boolean) {
    Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        Box(
            Modifier.size(10.dp).background(
                if (online) OnlineGreen else MaterialTheme.colorScheme.outline,
                CircleShape,
            ),
        )
        Spacer(Modifier.width(14.dp))
        Column {
            Text(name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Mono(ipv6)
        }
    }
}

@Composable
private fun Mono(text: String) {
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
private fun Centered(content: @Composable () -> Unit) {
    Column(
        Modifier.fillMaxSize().padding(32.dp),
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) { content() }
}
