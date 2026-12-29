package app.filetransfer

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.util.Log

/** Keeps the app, the processor and Wi-Fi awake while files are moving. */
class TransferService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private var cpu: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null
    private val update = object : Runnable {
        override fun run() {
            val running = Core.state.running
            if (running.isEmpty()) {
                stopSelf()
                return
            }
            getSystemService(NotificationManager::class.java).notify(1, notification(running))
            main.postDelayed(this, 1000)
        }
    }

    override fun onBind(i: Intent?) = null

    override fun onCreate() {
        super.onCreate()
        active = true
        val channel = NotificationChannel("transfers", "Transfers", NotificationManager.IMPORTANCE_LOW)
        getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        startForeground(1, notification(Core.state.running), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        cpu = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "FileTransfer:transfer").apply { acquire(24 * 3600_000L) }
        @Suppress("DEPRECATION")
        wifi = getSystemService(WifiManager::class.java)
            .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "FileTransfer").apply { acquire() }
        Net.listen(true)
        main.post(update)
    }

    override fun onStartCommand(i: Intent?, flags: Int, id: Int) = START_NOT_STICKY

    override fun onDestroy() {
        active = false
        main.removeCallbacks(update)
        cpu?.takeIf { it.isHeld }?.release()
        wifi?.takeIf { it.isHeld }?.release()
        if (!MainActivity.visible) Net.listen(false)
        super.onDestroy()
    }

    private fun notification(list: List<Transfer>): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val (total, done) = list.sumOf { it.total } to list.sumOf { it.done }
        val t = list.firstOrNull()
        val title = when {
            t == null -> "Preparing"
            t.sending -> "Sending to ${t.peer}"
            else -> "Receiving from ${t.peer}"
        }
        return Notification.Builder(this, "transfers")
            .setSmallIcon(R.drawable.ic_notify).setContentTitle(title)
            .setContentText("${size(done)} of ${size(total)}")
            .setProgress(1000, if (total > 0) (done * 1000.0 / total).toInt() else 0, total == 0L)
            .setOngoing(true).setOnlyAlertOnce(true).setContentIntent(open)
            .setForegroundServiceBehavior31()
            .build()
    }

    private fun Notification.Builder.setForegroundServiceBehavior31() = apply {
        if (android.os.Build.VERSION.SDK_INT >= 31) setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
    }

    companion object {
        private var active = false

        fun start(c: Context) {
            // Android only allows starting this while the app is on screen.
            if (active || !MainActivity.visible) return
            try {
                c.startForegroundService(Intent(c, TransferService::class.java))
                active = true
            } catch (e: IllegalStateException) {
                Log.w("FileTransfer", "cannot run in the background", e)
            }
        }
    }
}
