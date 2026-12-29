package app.filetransfer

import android.Manifest
import android.app.DownloadManager
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.text.format.DateUtils
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.util.Locale

fun size(b: Long): String {
    var v = b.toDouble()
    var u = 0
    while (v >= 1000 && u < 4) { v /= 1000; u++ }
    return if (u == 0) "$b B" else String.format(Locale.getDefault(), "%.1f %s", v, listOf("B", "KB", "MB", "GB", "TB")[u])
}

fun plural(n: Long, one: String) = if (n == 1L) "1 $one" else "$n ${one}s"

private fun duration(s: Long) = when {
    s < 60 -> "$s s"
    s < 3600 -> "${s / 60} min ${s % 60} s"
    else -> "${s / 3600} h ${s % 3600 / 60} min"
}

class MainActivity : ComponentActivity() {
    private val permissions = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {}

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        enableEdgeToEdge()
        if (saved == null) {
            Core.shared(intent)
            when {
                Build.VERSION.SDK_INT >= 33 -> permissions.launch(arrayOf(Manifest.permission.POST_NOTIFICATIONS))
                Build.VERSION.SDK_INT == 29 -> permissions.launch(arrayOf(Manifest.permission.WRITE_EXTERNAL_STORAGE))
            }
        }
        setContent {
            val dark = isSystemInDarkTheme()
            val brand = if (dark) darkColorScheme(primary = Color(0xFF9DBBFF), onPrimary = Color(0xFF0A2A6B), primaryContainer = Color(0xFF1E3F8F), onPrimaryContainer = Color(0xFFDCE6FF))
            else lightColorScheme(primary = Color(0xFF2563EB), primaryContainer = Color(0xFFDCE6FF), onPrimaryContainer = Color(0xFF0A2A6B))
            MaterialTheme(brand) { Main() }
        }
    }

    override fun onNewIntent(i: Intent) {
        super.onNewIntent(i)
        Core.shared(i)
    }

    override fun onStart() {
        super.onStart()
        visible = true
        Net.listen(true)
        Core.refresh()
    }

    override fun onStop() {
        visible = false
        if (Core.state.running.isEmpty()) Net.listen(false)
        super.onStop()
    }

    companion object {
        var visible = false
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Main() {
    val s = Core.state
    var dialog by rememberSaveable { mutableStateOf("") }
    Scaffold(topBar = {
        TopAppBar(
            title = {
                Column {
                    Text("FileTransfer", fontWeight = FontWeight.SemiBold)
                    Text("This device: ${s.name}", style = MaterialTheme.typography.bodySmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
                }
            },
            actions = {
                TextButton({ dialog = "history" }) { Text("History") }
                TextButton({ dialog = "settings" }) { Text("Settings") }
            },
        )
    }) { pad ->
        LazyColumn(
            Modifier.fillMaxSize().padding(pad),
            contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 24.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            val w = Modifier.widthIn(max = 640.dp).fillMaxWidth()
            if (Core.error.isNotEmpty()) item { ErrorText(Core.error, w) }
            item { Files(w) }
            item { Text("Send to", w.padding(top = 8.dp), style = MaterialTheme.typography.titleMedium) }
            if (s.peers.isEmpty()) item { Looking(w) }
            items(s.peers, { it.id }) { PeerCard(it, w) }
            item {
                OutlinedButton({ dialog = "connect" }, w) {
                    Text(if (Net.isJoined) Net.joinState else "Not listed, or no router?")
                }
            }
            item { SendButton(w) }
            if (s.transfers.isNotEmpty()) item {
                Row(w.padding(top = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text("Transfers", Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                    if (s.transfers.any { it.finished }) TextButton({ Core.action("clear") }) { Text("Clear finished") }
                }
            }
            items(s.transfers, { "t${it.id}" }) { TransferCard(it, w) }
        }
    }
    when (dialog) {
        "history" -> History { dialog = "" }
        "settings" -> SettingsDialog { dialog = "" }
        "connect" -> Connect { dialog = "" }
    }
    s.prompts.firstOrNull()?.let { key(it.id) { Ask(it) } }
}

@Composable
private fun Files(m: Modifier) {
    val files = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { Core.addFiles(it) }
    val folder = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { if (it != null) Core.addFolder(it) }
    OutlinedCard(m) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                val n = Core.items.size
                Text(if (n == 0) "Choose what to send" else "${plural(n.toLong(), "item")} selected", Modifier.weight(1f), style = MaterialTheme.typography.titleMedium)
                if (n > 0) TextButton({ Core.items.clear() }) { Text("Clear") }
            }
            for (i in Core.items.take(6)) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(i.name, Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                    TextButton({ Core.items.remove(i) }) { Text("Remove") }
                }
            }
            if (Core.items.size > 6) Text("and ${Core.items.size - 6} more")
            if (Core.reading > 0) LinearProgressIndicator(Modifier.fillMaxWidth())
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                FilledTonalButton({ files.launch(arrayOf("*/*")) }) { Text("Add files") }
                FilledTonalButton({ folder.launch(null) }) { Text("Add folder") }
            }
        }
    }
}

@Composable
private fun Looking(m: Modifier) {
    Text("Looking for devices… Open FileTransfer on the other one. Both must be on the same Wi-Fi.", m, style = MaterialTheme.typography.bodyMedium)
}

@Composable
private fun PeerCard(p: Peer, m: Modifier) {
    val selected = Core.target?.id == p.id
    val c = MaterialTheme.colorScheme
    OutlinedCard(
        { Core.target = p }, m,
        colors = CardDefaults.outlinedCardColors(if (selected) c.primaryContainer else c.surface),
        border = BorderStroke(if (selected) 2.dp else 1.dp, if (selected) c.primary else c.outlineVariant),
    ) {
        Column(Modifier.padding(14.dp)) {
            Text(p.name, fontWeight = FontWeight.SemiBold)
            Text(if (p.trusted) "${p.link} · paired" else p.link, style = MaterialTheme.typography.bodySmall)
        }
    }
}

@Composable
private fun SendButton(m: Modifier) {
    val t = Core.target?.takeIf { it.id.startsWith("addr:") || Core.state.peers.any { p -> p.id == it.id } }
    val ready = t != null && Core.items.isNotEmpty()
    Column(m, horizontalAlignment = Alignment.CenterHorizontally) {
        Button({ t?.let(Core::send) }, Modifier.fillMaxWidth().height(52.dp), enabled = ready) {
            Text(if (t == null) "Send" else "Send to ${t.name}", fontSize = 16.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
        }
        if (!ready) Text(
            if (Core.items.isEmpty()) "Add files first" else "Choose a device above",
            Modifier.padding(top = 4.dp), style = MaterialTheme.typography.bodySmall,
        )
    }
}

@Composable
private fun ErrorText(text: String, m: Modifier = Modifier) = Text(text, m, color = MaterialTheme.colorScheme.error)

@Composable
private fun TransferCard(t: Transfer, m: Modifier) {
    val context = LocalContext.current
    var details by remember { mutableStateOf(false) }
    val small = MaterialTheme.typography.bodySmall
    OutlinedCard(m) {
        Column(Modifier.padding(14.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(t.title.ifEmpty { "Preparing…" }, fontWeight = FontWeight.SemiBold, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
            Text((if (t.sending) "to " else "from ") + t.peer, style = small)
            when (t.status) {
                "active" -> {
                    LinearProgressIndicator({ if (t.total == 0L) 1f else t.done.toFloat() / t.total }, Modifier.fillMaxWidth())
                    if (t.done >= t.total) Text("Checking that every file is identical… ${t.filesDone} of ${t.files}", style = small)
                    else {
                        val left = if (t.speed > 1000) " · ${duration((t.total - t.done) / t.speed)} left" else ""
                        Text("${size(t.done)} of ${size(t.total)} · ${size(t.speed)}/s$left", style = small)
                    }
                    Text(t.current, style = small, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                }
                "connecting" -> Text("Connecting…")
                "waiting" -> Text("Waiting for ${t.peer} to accept…")
                "checking" -> Text("Checking what is already here…")
                "interrupted" -> Text("Connection lost. Continues automatically when the devices reconnect.")
                "done" -> Text("Done, verified identical · ${plural(t.files, "file")}, ${size(t.total)}", color = if (isSystemInDarkTheme()) Color(0xFF7BD89A) else Color(0xFF15803D))
                "errors" -> ErrorText("${plural(t.errors.size.toLong(), "item")} not transferred")
                "cancelled" -> Text(t.why.ifEmpty { "Cancelled" })
                "declined" -> ErrorText(t.why.ifEmpty { "${t.peer} declined" })
                else -> ErrorText(t.why)
            }
            if (details) for (e in t.errors) Text(e, style = small)
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                if (!t.finished) OutlinedButton({ Core.action("cancel", "${t.id}") }) { Text("Cancel") }
                if (!t.sending && t.status in listOf("done", "errors")) OutlinedButton({
                    runCatching { context.startActivity(Intent(DownloadManager.ACTION_VIEW_DOWNLOADS)) }
                }) { Text("Open Downloads") }
                if (t.errors.isNotEmpty()) TextButton({ details = !details }) { Text(if (details) "Hide details" else "Details") }
            }
        }
    }
}

@Composable
private fun Ask(p: Prompt) {
    val fixed = androidx.compose.ui.window.DialogProperties(dismissOnClickOutside = false, dismissOnBackPress = false)
    when (p.kind) {
        "show" -> AlertDialog(
            {}, {}, properties = fixed, title = { Text("Pair with a new device") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    Text("\"${p.peer}\" wants to connect. Type this code there:")
                    Text(p.code.chunked(3).joinToString(" "), Modifier.align(Alignment.CenterHorizontally), fontSize = 40.sp, fontWeight = FontWeight.Bold, color = MaterialTheme.colorScheme.primary)
                    Text("Not you? Ignore this. Without the code nobody can connect.", style = MaterialTheme.typography.bodySmall)
                }
            },
        )
        "enter" -> {
            var code by rememberSaveable { mutableStateOf("") }
            val focus = remember { FocusRequester() }
            LaunchedEffect(Unit) { focus.requestFocus() }
            AlertDialog(
                {}, properties = fixed, title = { Text("Pair with a new device") },
                confirmButton = { Button({ Core.answer(p, code) }, enabled = code.length == 6) { Text("Pair") } },
                dismissButton = { TextButton({ Core.answer(p, null) }) { Text("Cancel") } },
                text = {
                    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        Text("Type the 6-digit code shown on \"${p.peer}\". You only do this once.")
                        OutlinedTextField(
                            code, { code = it.filter(Char::isDigit).take(6) }, Modifier.fillMaxWidth().focusRequester(focus), singleLine = true,
                            label = { Text("Code") }, keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number, imeAction = ImeAction.Done),
                            keyboardActions = KeyboardActions { if (code.length == 6) Core.answer(p, code) },
                        )
                    }
                },
            )
        }
        else -> AlertDialog(
            {}, properties = fixed, title = { Text("${p.peer} wants to send you files") },
            confirmButton = { Button({ Core.answer(p, "yes") }) { Text("Accept") } },
            dismissButton = { TextButton({ Core.answer(p, null) }) { Text("Decline") } },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(p.title, fontWeight = FontWeight.SemiBold)
                    Text("${plural(p.files.toLong(), "file")}, ${size(p.bytes)}")
                    Text("Saved in Download/FileTransfer", style = MaterialTheme.typography.bodySmall)
                }
            },
        )
    }
}

@Composable
private fun Connect(close: () -> Unit) {
    val context = LocalContext.current
    var address by rememberSaveable { mutableStateOf("") }
    var ssid by rememberSaveable { mutableStateOf("FileTransfer-") }
    var password by rememberSaveable { mutableStateOf("") }
    val head = MaterialTheme.typography.titleSmall
    AlertDialog(
        close, confirmButton = { TextButton(close) { Text("Close") } }, title = { Text("Connect") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Join a direct network", style = head)
                Text("On the PC press \"Connect without a router\", then \"Create a direct network\", and enter what it shows.")
                if (Net.isJoined) {
                    Text(Net.joinState)
                    OutlinedButton({ Net.leave() }) { Text("Leave and return to normal Wi-Fi") }
                } else {
                    OutlinedTextField(ssid, { ssid = it }, Modifier.fillMaxWidth(), singleLine = true, label = { Text("Network") })
                    OutlinedTextField(password, { password = it }, Modifier.fillMaxWidth(), singleLine = true, label = { Text("Password") })
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button({ Net.join(ssid, password) }) { Text("Join") }
                        Text(Net.joinState, style = MaterialTheme.typography.bodySmall)
                    }
                }
                HorizontalDivider()
                Text("Or use this phone's hotspot", style = head)
                Text("Turn on the hotspot and connect the other device to it. Mobile data can stay off.")
                OutlinedButton({
                    val tether = Intent().setClassName("com.android.settings", "com.android.settings.TetherSettings")
                    runCatching { context.startActivity(tether) }
                        .onFailure { runCatching { context.startActivity(Intent(Settings.ACTION_WIRELESS_SETTINGS)) } }
                }) { Text("Open hotspot settings") }
                HorizontalDivider()
                Text("Or enter an address", style = head)
                val a = address.trim()
                val valid = Regex("""(\d{1,3})(\.\d{1,3}){3}(:\d{1,5})?""").matches(a) && a.substringBefore(':').split('.').all { it.toInt() < 256 }
                val use = { Core.target = Peer("addr:$a", a, "", false); close() }
                OutlinedTextField(
                    address, { address = it }, Modifier.fillMaxWidth(), singleLine = true, label = { Text("For example 192.168.1.20") },
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal, imeAction = ImeAction.Done),
                    keyboardActions = KeyboardActions { if (valid) use() },
                )
                Button(use, enabled = valid) { Text("Use this address") }
                Text("This device: ${Core.state.addresses.joinToString().ifEmpty { "not connected" }}", style = MaterialTheme.typography.bodySmall)
            }
        },
    )
}

@Composable
private fun SettingsDialog(close: () -> Unit) {
    var name by rememberSaveable { mutableStateOf(Core.state.name) }
    AlertDialog(
        close, title = { Text("Settings") },
        confirmButton = { Button({ Core.action("rename", name); close() }) { Text("Save") } },
        dismissButton = { TextButton(close) { Text("Cancel") } },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(name, { name = it.take(40) }, Modifier.fillMaxWidth(), singleLine = true, label = { Text("Name others see") })
                Text("Received files are saved in Download/FileTransfer.")
                Text("Paired devices", style = MaterialTheme.typography.titleSmall)
                if (Core.state.trusted.isEmpty()) Text("None yet. Pairing happens at the first transfer.")
                for (t in Core.state.trusted) Row(verticalAlignment = Alignment.CenterVertically) {
                    Text(t.name, Modifier.weight(1f))
                    TextButton({ Core.action("untrust", t.key) }) { Text("Remove") }
                }
            }
        },
    )
}

@Composable
private fun History(close: () -> Unit) {
    AlertDialog(
        close, title = { Text("History") },
        confirmButton = { TextButton(close) { Text("Close") } },
        dismissButton = { if (Core.state.history.isNotEmpty()) TextButton({ Core.action("clearHistory") }) { Text("Clear") } },
        text = {
            if (Core.state.history.isEmpty()) Text("No transfers yet.")
            LazyColumn(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                items(Core.state.history) {
                    Column {
                        Text("${it.title} ${if (it.sent) "to" else "from"} ${it.peer}", fontWeight = FontWeight.SemiBold)
                        Text("${DateUtils.getRelativeTimeSpanString(it.time * 1000)} · ${size(it.bytes)} · ${it.result}", style = MaterialTheme.typography.bodySmall)
                    }
                }
            }
        },
    )
}
