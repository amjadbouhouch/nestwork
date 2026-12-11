package dev.nestwork.android.ui

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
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
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.nestwork.android.files.FilesHub
import dev.nestwork.android.files.ReceivedFile
import dev.nestwork.android.files.TransferPhase
import dev.nestwork.android.files.TransferRow
import dev.nestwork.android.files.WaitingOffer
import dev.nestwork.android.files.formatSize
import dev.nestwork.android.files.percent
import dev.nestwork.android.files.filesLive
import dev.nestwork.android.files.transferLabel
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.launch

/** Files: the approval switch, offers that wait, what moves now, and what arrived. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun FilesScreen(connected: Boolean, onBack: () -> Unit) {
    val ctx = LocalContext.current
    remember { FilesHub.load(ctx) }
    val ui by FilesHub.ui.collectAsStateWithLifecycle()
    val snack = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val live = filesLive(ui)

    Scaffold(
        snackbarHost = { SnackbarHost(snack) },
        topBar = {
            TopAppBar(
                navigationIcon = {
                    IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back") }
                },
                title = { Text("Files") },
            )
        },
    ) { pad ->
        LazyColumn(Modifier.fillMaxSize().padding(pad), contentPadding = PaddingValues(bottom = 24.dp)) {
            item(key = "approval") {
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Column(Modifier.weight(1f)) {
                        Text("Require approval", style = MaterialTheme.typography.titleMedium)
                        Text(
                            if (ui.approval) "Each file waits for your OK." else "Files from your devices save to Downloads/Nestwork.",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    Switch(
                        checked = ui.approval,
                        onCheckedChange = { FilesHub.setApproval(ctx, it) },
                        modifier = Modifier.semantics { contentDescription = "Require approval" },
                    )
                }
                HorizontalDivider()
            }
            if (!connected) {
                item(key = "offline") {
                    Text(
                        "Not connected: nothing is sent or received until you connect.",
                        modifier = Modifier.padding(16.dp),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            if (ui.waiting.isNotEmpty()) {
                item(key = "h-wait") { Header("Waiting") }
                items(ui.waiting, key = { "w${it.id}" }) { o ->
                    WaitingLine(o)
                    HorizontalDivider()
                }
            }
            if (live.isNotEmpty()) {
                item(key = "h-live") { Header("In progress") }
                items(live, key = { "t${it.id}" }) { t ->
                    TransferLine(t)
                    HorizontalDivider()
                }
            }
            item(key = "h-recv") { Header("Received") }
            if (ui.received.isEmpty()) {
                item(key = "none") {
                    Text(
                        "Files your devices send appear here. To send from this phone, use Share in any app and pick Nestwork.",
                        modifier = Modifier.padding(horizontal = 16.dp),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            } else {
                items(ui.received, key = { "r${it.atMs}:${it.uri}" }) { f ->
                    ReceivedLine(f) {
                        if (!FilesHub.open(ctx, f)) scope.launch { snack.showSnackbar("No app here opens this file, or it was moved.") }
                    }
                    HorizontalDivider()
                }
            }
        }
    }
}

@Composable
private fun Header(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 20.dp, bottom = 4.dp),
    )
}

@Composable
private fun WaitingLine(o: WaitingOffer) {
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp)) {
        Text(o.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
        Text(
            "From ${o.from} · ${formatSize(o.size)}" + (o.reason?.let { " · $it" } ?: ""),
            style = MaterialTheme.typography.bodyMedium,
            color = if (o.reason != null) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Row {
            TextButton(onClick = { FilesHub.receiver?.accept(o.id) }) { Text("Accept") }
            TextButton(onClick = { FilesHub.receiver?.decline(o.id) }) { Text("Decline") }
        }
    }
}

@Composable
private fun TransferLine(t: TransferRow) {
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(t.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(
                    transferLabel(t),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            TextButton(onClick = { FilesHub.receiver?.cancelTransfer(t.id) }) { Text("Cancel") }
        }
        Spacer(Modifier.height(6.dp))
        if (t.phase == TransferPhase.Offered) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
        } else {
            LinearProgressIndicator(progress = { percent(t.transferred, t.size) / 100f }, modifier = Modifier.fillMaxWidth())
        }
    }
}

@Composable
private fun ReceivedLine(f: ReceivedFile, onOpen: () -> Unit) {
    Row(Modifier.fillMaxWidth().clickable(onClick = onOpen).padding(horizontal = 16.dp, vertical = 12.dp)) {
        Column(Modifier.weight(1f)) {
            Text(f.name, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis)
            Text(
                "From ${f.from} · ${formatSize(f.size)} · ${DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT).format(Date(f.atMs))}",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        Spacer(Modifier.width(8.dp))
    }
}
