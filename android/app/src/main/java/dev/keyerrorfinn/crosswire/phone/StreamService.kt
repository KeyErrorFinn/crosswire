package dev.keyerrorfinn.crosswire.phone

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.service.quicksettings.TileService

/** What the page last said about the stream: read by the notification and the Quick Settings tile. */
object StreamState {
    @Volatile var streaming = false
    /** The phone sends its microphone in this session. */
    @Volatile var hasMic = false
    @Volatile var muted = false
    /** Set by the activity: passes "mute" or "stop" to the page. */
    @Volatile var listener: ((String) -> Unit)? = null

    /** Tell the tile to refresh itself. */
    fun changed(context: Context) {
        runCatching { TileService.requestListeningState(context, ComponentName(context, MicTileService::class.java)) }
    }
}

/**
 * Keeps the app's process alive and its microphone/camera allowed while a stream runs, even with the
 * screen off or another app in front. The streaming itself happens in the WebView; this service only
 * holds the notification (with Mute and Stop buttons) and the wake/Wi-Fi locks.
 */
class StreamService : Service() {
    private var wake: PowerManager.WakeLock? = null
    private var wifi: WifiManager.WifiLock? = null
    private var started = false

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            // Buttons in the notification: the page does the work.
            ACTION_MUTE -> { StreamState.listener?.invoke("mute"); return START_NOT_STICKY }
            ACTION_STOP -> { StreamState.listener?.invoke("stop"); return START_NOT_STICKY }
            ACTION_UPDATE -> if (started) { notifyState(); return START_NOT_STICKY }
        }
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, getString(R.string.notification_channel), NotificationManager.IMPORTANCE_LOW)
        )
        val notification = buildNotification()
        if (Build.VERSION.SDK_INT >= 29) {
            // Only declare what we are allowed to use, otherwise Android refuses to start the service.
            var types = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
            if (granted(Manifest.permission.RECORD_AUDIO)) types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
            if (granted(Manifest.permission.CAMERA)) types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
            startForeground(NOTIFICATION_ID, notification, types)
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
        started = true

        if (wake == null) {
            wake = getSystemService(PowerManager::class.java)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "crosswire:stream").apply { acquire() }
            @Suppress("DEPRECATION")
            val mode = if (Build.VERSION.SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else WifiManager.WIFI_MODE_FULL_HIGH_PERF
            wifi = applicationContext.getSystemService(WifiManager::class.java)
                .createWifiLock(mode, "crosswire:stream").apply { acquire() }
        }
        return START_NOT_STICKY
    }

    private fun buildNotification(): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val b = Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_stat)
            .setContentTitle(getString(R.string.notification_title))
            .setContentText(getString(if (StreamState.hasMic && StreamState.muted) R.string.notification_muted else R.string.notification_text))
            .setContentIntent(open)
            .setOngoing(true)
        if (StreamState.hasMic) {
            val label = getString(if (StreamState.muted) R.string.action_unmute else R.string.action_mute)
            b.addAction(Notification.Action.Builder(Icon.createWithResource(this, R.drawable.ic_stat), label, action(ACTION_MUTE, 1)).build())
        }
        b.addAction(Notification.Action.Builder(Icon.createWithResource(this, R.drawable.ic_stat), getString(R.string.action_stop), action(ACTION_STOP, 2)).build())
        return b.build()
    }

    private fun action(name: String, code: Int): PendingIntent =
        PendingIntent.getService(this, code, Intent(this, StreamService::class.java).setAction(name), PendingIntent.FLAG_IMMUTABLE)

    private fun notifyState() {
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, buildNotification())
    }

    private fun granted(permission: String) = checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED

    override fun onDestroy() {
        wake?.takeIf { it.isHeld }?.release()
        wifi?.takeIf { it.isHeld }?.release()
        wake = null
        wifi = null
        started = false
        super.onDestroy()
    }

    companion object {
        private const val CHANNEL = "streaming"
        private const val NOTIFICATION_ID = 1
        const val ACTION_MUTE = "dev.keyerrorfinn.crosswire.phone.MUTE"
        const val ACTION_STOP = "dev.keyerrorfinn.crosswire.phone.STOP"
        const val ACTION_UPDATE = "dev.keyerrorfinn.crosswire.phone.UPDATE"
    }
}
