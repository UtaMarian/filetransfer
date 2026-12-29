package app.filetransfer

import android.app.Application
import android.content.Intent
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.Uri
import android.net.wifi.WifiManager
import android.net.wifi.WifiNetworkSpecifier
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.provider.Settings
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import kotlin.concurrent.thread

/** Functions implemented in Rust (crates/android). Its members are looked up by name. */
class Native {
    fun wake() = Core.refresh()

    /** Called by the engine on its own threads; it closes the descriptor. */
    fun openFd(uri: String): Int = Core.openFd(Uri.parse(uri))

    companion object {
        @JvmStatic external fun start(dataDir: String, name: String, downloads: String, bridge: Native): String
        @JvmStatic external fun state(): String
        @JvmStatic external fun send(target: String, name: String, items: String): Boolean
        @JvmStatic external fun answer(id: Long, answer: String?)
        @JvmStatic external fun action(what: String, arg: String)
    }
}

data class Peer(val id: String, val name: String, val link: String, val trusted: Boolean)
data class Prompt(val id: Long, val kind: String, val peer: String, val code: String, val title: String, val files: Int, val bytes: Long)
data class Trusted(val name: String, val key: String)
data class Past(val time: Long, val sent: Boolean, val peer: String, val title: String, val bytes: Long, val result: String)
data class Transfer(
    val id: Long, val sending: Boolean, val status: String, val why: String, val finished: Boolean,
    val peer: String, val title: String, val link: String, val current: String, val errors: List<String>,
    val total: Long, val done: Long, val speed: Long, val files: Long, val filesDone: Long,
)
data class State(
    val name: String = "", val addresses: List<String> = listOf(), val peers: List<Peer> = listOf(),
    val prompts: List<Prompt> = listOf(), val transfers: List<Transfer> = listOf(),
    val trusted: List<Trusted> = listOf(), val history: List<Past> = listOf(),
) {
    val running get() = transfers.filter { !it.finished }
}

/** One line in the list of things to send: a file, or a folder with its content. */
class Item(val name: String, val entries: List<Pair<String, String>>)

class App : Application() {
    override fun onCreate() {
        super.onCreate()
        Core.start(this)
    }
}

object Core {
    private lateinit var app: App
    private val main = Handler(Looper.getMainLooper())
    private val tick = Runnable { refresh() }

    var state by mutableStateOf(State())
        private set
    var error by mutableStateOf("")
    val items = mutableStateListOf<Item>()
    var reading by mutableStateOf(0)
        private set
    var target by mutableStateOf<Peer?>(null)

    val downloads: File
        get() = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "FileTransfer")

    fun start(app: App) {
        this.app = app
        val copies = File(app.cacheDir, "send")
        copies.deleteRecursively()
        System.loadLibrary("ft_android")
        val name = Settings.Global.getString(app.contentResolver, Settings.Global.DEVICE_NAME) ?: Build.MODEL
        error = Native.start(app.filesDir.path, name, downloads.path, Native())
        Net.start(app)
        refresh()
    }

    // ------------------------------------------------------------ state

    fun refresh() {
        if (Looper.myLooper() != main.looper) {
            main.post(tick)
            return
        }
        main.removeCallbacks(tick)
        state = parse(JSONObject(Native.state()))
        if (state.running.isNotEmpty()) TransferService.start(app)
        main.postDelayed(tick, if (state.running.isNotEmpty()) 300 else 1000)
    }

    private fun <T> JSONArray?.map(f: (JSONObject) -> T): List<T> =
        if (this == null) listOf() else (0 until length()).map { f(getJSONObject(it)) }

    private fun JSONArray?.strings(): List<String> =
        if (this == null) listOf() else (0 until length()).map { getString(it) }

    private fun parse(j: JSONObject) = State(
        name = j.optString("name"),
        addresses = j.optJSONArray("addresses").strings(),
        peers = j.optJSONArray("peers").map {
            Peer(it.getString("id"), it.getString("name"), it.getString("link"), it.getBoolean("trusted"))
        },
        prompts = j.optJSONArray("prompts").map {
            Prompt(
                it.getLong("id"), it.getString("kind"), it.getString("peer"), it.optString("code"),
                it.optString("title"), it.optInt("files"), it.optLong("bytes"),
            )
        },
        transfers = j.optJSONArray("transfers").map {
            Transfer(
                it.getLong("id"), it.getBoolean("sending"), it.getString("status"), it.getString("why"),
                it.getBoolean("finished"), it.getString("peer"), it.getString("title"), it.getString("link"),
                it.getString("current"), it.getJSONArray("errors").strings(), it.getLong("total"),
                it.getLong("done"), it.getLong("speed"), it.getLong("files"), it.getLong("filesDone"),
            )
        },
        trusted = j.optJSONArray("trusted").map { Trusted(it.getString("name"), it.getString("key")) },
        history = j.optJSONArray("history").map {
            Past(
                it.getLong("time"), it.getBoolean("sent"), it.getString("peer"),
                it.getString("title"), it.getLong("bytes"), it.getString("result"),
            )
        },
    )

    // ---------------------------------------------------------- actions

    fun answer(p: Prompt, a: String?) {
        Native.answer(p.id, a)
        main.postDelayed(tick, 100)
    }

    fun action(what: String, arg: String = "") {
        Native.action(what, arg)
        refresh()
    }

    fun send(to: Peer) {
        val list = JSONArray()
        for (i in items) for ((name, uri) in i.entries) list.put(JSONObject().put("name", name).put("uri", uri))
        if (Native.send(to.id, to.name, list.toString())) items.clear()
        refresh()
    }

    // ------------------------------------------------------------ files

    private fun inBackground(f: () -> List<Item>) {
        reading++
        thread {
            val found = try {
                f()
            } catch (e: Exception) {
                Log.w("FileTransfer", "cannot read the selection", e)
                main.post { error = "Some of the files could not be read" }
                listOf()
            }
            main.post {
                reading--
                items.addAll(found)
            }
        }
    }

    fun addFiles(uris: List<Uri>) = inBackground {
        // Other apps may only hand over content they granted access to, never our own private files.
        uris.filter { it.scheme == "content" }.map { uri ->
            val name = displayName(uri)
            Item(name, listOf(name to uri.toString()))
        }
    }

    private fun displayName(uri: Uri): String {
        val found = runCatching {
            app.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                if (it.moveToFirst()) it.getString(0) else null
            }
        }.getOrNull()
        return (found ?: uri.lastPathSegment ?: "file").replace('/', '_')
    }

    fun addFolder(tree: Uri) = inBackground {
        val entries = mutableListOf<Pair<String, String>>()
        val root = DocumentsContract.getTreeDocumentId(tree)
        val top = displayName(DocumentsContract.buildDocumentUriUsingTree(tree, root))
        val todo = ArrayDeque(listOf(top to root))
        while (todo.isNotEmpty()) {
            val (path, id) = todo.removeFirst()
            entries.add(path to "")
            val columns = arrayOf(
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                DocumentsContract.Document.COLUMN_MIME_TYPE,
            )
            val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, id)
            app.contentResolver.query(children, columns, null, null, null)?.use {
                while (it.moveToNext()) {
                    val name = path + "/" + it.getString(1).replace('/', '_')
                    if (it.getString(2) == DocumentsContract.Document.MIME_TYPE_DIR) todo.add(name to it.getString(0))
                    else entries.add(name to DocumentsContract.buildDocumentUriUsingTree(tree, it.getString(0)).toString())
                }
            }
        }
        listOf(Item(top, entries))
    }

    /** Returns -1 if the file cannot be opened. */
    fun openFd(uri: Uri): Int = try {
        val direct = app.contentResolver.openFileDescriptor(uri, "r")!!
        if (direct.statSize >= 0) direct.detachFd()
        else {
            // Cloud files arrive as a stream; the engine needs a real file to check and resume.
            direct.close()
            ParcelFileDescriptor.open(localCopy(uri), ParcelFileDescriptor.MODE_READ_ONLY).detachFd()
        }
    } catch (e: Exception) {
        Log.w("FileTransfer", "cannot open $uri", e)
        -1
    }

    @Synchronized
    private fun localCopy(uri: Uri): File {
        val digest = java.security.MessageDigest.getInstance("SHA-256").digest(uri.toString().toByteArray())
        val copy = File(File(app.cacheDir, "send").apply { mkdirs() }, digest.joinToString("") { "%02x".format(it) })
        if (!copy.exists()) {
            val part = File(copy.path + ".tmp")
            app.contentResolver.openInputStream(uri)!!.use { i -> part.outputStream().use { i.copyTo(it) } }
            check(part.renameTo(copy))
        }
        return copy
    }

    fun shared(i: Intent) {
        val uris = when (i.action) {
            Intent.ACTION_SEND -> listOfNotNull(@Suppress("DEPRECATION") i.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))
            Intent.ACTION_SEND_MULTIPLE -> @Suppress("DEPRECATION") i.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
            else -> listOf()
        }
        if (uris.isNotEmpty()) addFiles(uris)
    }
}

/** Keeps the engine's sockets on Wi-Fi, also when that Wi-Fi has no internet. */
object Net {
    private lateinit var cm: ConnectivityManager
    private lateinit var wifi: WifiManager
    private lateinit var multicast: WifiManager.MulticastLock
    private var wifiNetwork: Network? = null
    private var defaultIsWifi = false
    private var request: ConnectivityManager.NetworkCallback? = null
    private var joined: Network? = null
    var joinState by mutableStateOf("")
        private set

    fun start(app: App) {
        cm = app.getSystemService(ConnectivityManager::class.java)
        wifi = app.getSystemService(WifiManager::class.java)
        multicast = wifi.createMulticastLock("FileTransfer").apply { setReferenceCounted(false) }
        val main = Handler(Looper.getMainLooper())
        val anyWifi = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
        cm.registerNetworkCallback(anyWifi, object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(n: Network) { wifiNetwork = n; bind() }
            override fun onLinkPropertiesChanged(n: Network, l: LinkProperties) = bind()
            override fun onLost(n: Network) { if (wifiNetwork == n) wifiNetwork = null; bind() }
        }, main)
        cm.registerDefaultNetworkCallback(object : ConnectivityManager.NetworkCallback() {
            override fun onCapabilitiesChanged(n: Network, c: NetworkCapabilities) {
                defaultIsWifi = c.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
                bind()
            }
            override fun onLost(n: Network) { defaultIsWifi = false; bind() }
        }, main)
    }

    /** Without this Android would try to reach the other device over mobile data. */
    private fun bind() {
        cm.bindProcessToNetwork(joined ?: wifiNetwork.takeIf { !defaultIsWifi })
    }

    /** Some phones drop broadcasts, which announce other devices, unless this is held. */
    fun listen(on: Boolean) = if (on) multicast.acquire() else multicast.release()

    fun join(ssid: String, password: String) {
        leave()
        val spec = try {
            WifiNetworkSpecifier.Builder().setSsid(ssid.trim()).setWpa2Passphrase(password.trim()).build()
        } catch (e: IllegalArgumentException) {
            joinState = "Check the network name and password"
            return
        }
        joinState = "Connecting…"
        val r = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET).setNetworkSpecifier(spec).build()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(n: Network) { joined = n; joinState = "Connected to ${ssid.trim()}"; bind() }
            override fun onUnavailable() { request = null; joinState = "Could not connect. Check the name and password." }
            override fun onLost(n: Network) { joined = null; joinState = "The connection was lost"; bind() }
        }
        request = cb
        cm.requestNetwork(r, cb, Handler(Looper.getMainLooper()), 60_000)
    }

    val isJoined get() = joined != null

    fun leave() {
        request?.let { runCatching { cm.unregisterNetworkCallback(it) } }
        request = null
        joined = null
        joinState = ""
        bind()
    }
}
