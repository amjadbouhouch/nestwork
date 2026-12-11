package dev.nestwork.android.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.nestwork.android.files.formatSize
import dev.nestwork.android.files.shareSummary
import dev.nestwork.android.vpn.Phase

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ShareScreen(vm: ShareViewModel, onClose: () -> Unit, onOpenNestwork: () -> Unit, onDone: (String) -> Unit) {
    val items by vm.items.collectAsStateWithLifecycle()
    val targets by vm.targets.collectAsStateWithLifecycle()
    val send by vm.send.collectAsStateWithLifecycle()
    val tunnel by vm.tunnel.collectAsStateWithLifecycle()

    val done = send as? SendUi.Finished
    LaunchedEffect(done) {
        if (done != null) onDone(sendResult(done))
    }

    Scaffold(
        topBar = {
            TopAppBar(
                navigationIcon = { IconButton(onClick = onClose) { Icon(Icons.Filled.Close, contentDescription = "Close") } },
                title = {
                    Column {
                        Text("Send with Nestwork")
                        items?.takeIf { it.isNotEmpty() }?.let { list ->
                            val total = list.mapNotNull { it.size }.takeIf { it.size == list.size }?.sum()
                            Text(
                                shareSummary(list.map { it.name }) + (total?.let { " · ${formatSize(it)}" } ?: ""),
                                style = MaterialTheme.typography.bodyMedium,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                        }
                    }
                },
            )
        },
    ) { pad ->
        Column(Modifier.fillMaxSize().padding(pad)) {
            val list = items
            when {
                list == null -> Centered { CircularProgressIndicator() }
                list.isEmpty() -> Centered {
                    Text("Nothing to send", style = MaterialTheme.typography.titleLarge)
                    Spacer(Modifier.height(8.dp))
                    Text(
                        "Nestwork sends files. What was shared is not a file Nestwork can read.",
                        textAlign = TextAlign.Center,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                send is SendUi.Sending -> {
                    val s = send as SendUi.Sending
                    Centered {
                        Text("Sending to ${s.to}", style = MaterialTheme.typography.titleLarge, textAlign = TextAlign.Center)
                        Spacer(Modifier.height(16.dp))
                        LinearProgressIndicator(
                            progress = { if (s.total == 0) 0f else s.done.toFloat() / s.total },
                            modifier = Modifier.fillMaxWidth(),
                        )
                        Spacer(Modifier.height(8.dp))
                        Text("${s.done} of ${s.total}", color = MaterialTheme.colorScheme.onSurfaceVariant)
                    }
                }
                tunnel.phase != Phase.Connected -> Centered {
                    Text("Not connected", style = MaterialTheme.typography.titleLarge)
                    Spacer(Modifier.height(8.dp))
                    Text(
                        "Connect Nestwork to send to your devices, then share again.",
                        textAlign = TextAlign.Center,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Spacer(Modifier.height(24.dp))
                    Button(onClick = onOpenNestwork) { Text("Open Nestwork") }
                }
                else -> when (val t = targets) {
                    Targets.Loading -> Centered { CircularProgressIndicator() }
                    is Targets.Failed -> Centered {
                        Text(t.message, textAlign = TextAlign.Center)
                        Spacer(Modifier.height(16.dp))
                        Button(onClick = vm::retry) { Text("Retry") }
                    }
                    is Targets.Ready -> if (t.list.isEmpty()) {
                        Centered { Text("No other devices on your networks yet.", textAlign = TextAlign.Center) }
                    } else {
                        LazyColumn {
                            items(t.list, key = { it.nodeId }) { d ->
                                Row(
                                    Modifier.fillMaxWidth().clickable { vm.sendTo(d) }.padding(horizontal = 16.dp, vertical = 16.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    StatusDot(d.online, d.active)
                                    Spacer(Modifier.width(14.dp))
                                    Column(Modifier.weight(1f)) {
                                        Text(d.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                                        Text(
                                            statusLabel(d.online, d.active),
                                            style = MaterialTheme.typography.bodyMedium,
                                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        )
                                    }
                                }
                                HorizontalDivider()
                            }
                        }
                    }
                }
            }
        }
    }
}

/** The toast after a send: Rayfish has the offer; the transfer itself shows in notifications. */
fun sendResult(r: SendUi.Finished): String = when {
    r.failed == 0 -> "Sending to ${r.to}. Progress is in your notifications."
    r.sent == 0 -> "Not sent: ${r.reason ?: "something went wrong."}"
    else -> "${r.sent} sent to ${r.to}, ${r.failed} not: ${r.reason ?: "something went wrong."}"
}
