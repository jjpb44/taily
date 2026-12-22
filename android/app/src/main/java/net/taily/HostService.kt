package net.taily

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject

/**
 * ForegroundService hosting the Android peer as a Taily host:
 * MediaProjection → ScreenCaptureEncoder (MediaCodec) → Rust core via JNI,
 * with the HTTP signaling server running inside Rust.
 */
class HostService : Service() {
    companion object {
        const val ACTION_START = "net.taily.action.START_HOST"
        const val ACTION_STOP = "net.taily.action.STOP_HOST"
        const val EXTRA_RESULT_CODE = "resultCode"
        const val EXTRA_RESULT_DATA = "resultData"
        const val EXTRA_CAPS = "caps"
        private const val CHANNEL_ID = "taily_host"
        private const val NOTIF_ID = 1001

        @Volatile
        var running: Boolean = false
            private set

        @Volatile
        var lastError: String? = null
            private set
    }

    private var projection: MediaProjection? = null
    private var encoder: ScreenCaptureEncoder? = null
    private val encoderLock = Any()
    private val codecSyncHandler = Handler(Looper.getMainLooper())
    private var capsJson: String = "{}"
    @Volatile
    private var requestedCodec: String = "h264"
    @Volatile
    private var restartingEncoder: Boolean = false

    private val codecSyncTicker = object : Runnable {
        override fun run() {
            syncNegotiatedCodec()
            codecSyncHandler.postDelayed(this, 500)
        }
    }

    private fun normalizeCodec(raw: String): String {
        val v = raw.lowercase()
        return if (v == "h265" || v == "hevc") "h265" else if (v == "h264") "h264" else ""
    }

    private val projectionCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            stopCapture()
            stopSelf()
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        createChannel()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopCapture()
            stopForeground(true)
            stopSelf()
            return START_NOT_STICKY
        }
        startForegroundCompat(buildNotification())
        val resultCode = intent?.getIntExtra(EXTRA_RESULT_CODE, Activity.RESULT_CANCELED)
            ?: Activity.RESULT_CANCELED
        val data: Intent? = if (intent == null) null else if (Build.VERSION.SDK_INT >= 33) {
            intent.getParcelableExtra(EXTRA_RESULT_DATA, Intent::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(EXTRA_RESULT_DATA)
        }
        if (intent == null || resultCode != Activity.RESULT_OK || data == null) {
            lastError = "MediaProjection consent missing"
            stopSelf()
            return START_NOT_STICKY
        }
        val capsJson = intent.getStringExtra(EXTRA_CAPS) ?: "{}"
        try {
            startCapture(resultCode, data, capsJson)
        } catch (e: Throwable) {
            lastError = "capture start failed: ${e.message}"
            notificationManager().notify(NOTIF_ID, buildNotification("Error: ${e.message}"))
            stopCapture()
            stopSelf()
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        stopCapture()
        super.onDestroy()
    }

    private fun startCapture(resultCode: Int, data: Intent, capsJson: String) {
        stopCapture()
        this.capsJson = capsJson
        val mpm = getSystemService(MediaProjectionManager::class.java)
        val mp = mpm.getMediaProjection(resultCode, data)
            ?: throw IllegalStateException("getMediaProjection returned null")
        mp.registerCallback(projectionCallback, Handler(Looper.getMainLooper()))
        projection = mp

        val enc = ScreenCaptureEncoder(this, mp, JSONObject(capsJson))
        requestedCodec = normalizeCodec(JSONObject(capsJson).optString("codec", "h264"))
            .ifEmpty { "h264" }
        enc.start()
        encoder = enc

        // Hand Rust the codec actually chosen (HEVC or H.264 fallback) and the
        // Wi-Fi/LAN IPv4 the controller must reach (so the ICE candidate is not
        // loopback). Rust also auto-detects; this is the authoritative hint.
        val caps = JSONObject(capsJson).put("codec", enc.codecName)
        val localIps = HostControl.localIpv4s()
        val localIp = localIps.firstOrNull() ?: "0.0.0.0"
        if (localIp != "0.0.0.0") caps.put("localIp", localIp)
        if (localIps.isNotEmpty()) caps.put("localIps", JSONArray(localIps))
        Log.d("Taily", "detected localIps=$localIps localIp=$localIp")
        Log.d("Taily", "caps=${caps}")
        val rc = TailyHost.nativeStart(caps.toString())
        if (rc != 0) throw IllegalStateException("TailyHost.nativeStart failed ($rc)")
        try {
            Log.d("Taily", "nativeStart ok status=${TailyHost.nativeStatus()}")
        } catch (e: Throwable) {
            Log.d("Taily", "nativeStatus failed: ${e.message}")
        }
        running = true
        lastError = null
        notificationManager().notify(
            NOTIF_ID,
            buildNotification("Streaming ${enc.codecName.uppercase()} ${enc.width}x${enc.height}")
        )
        codecSyncHandler.removeCallbacks(codecSyncTicker)
        codecSyncHandler.postDelayed(codecSyncTicker, 500)
    }

    /** Poll Rust status; restart the encoder if negotiation picked another codec. */
    private fun syncNegotiatedCodec() {
        if (!running || restartingEncoder) return
        val status = runCatching { JSONObject(TailyHost.nativeStatus()) }.getOrNull() ?: return
        if (status.isNull("negotiatedCodec")) return
        val negotiated = normalizeCodec(status.optString("negotiatedCodec", ""))
        if (negotiated.isEmpty() || negotiated == requestedCodec) return
        restartingEncoder = true
        Thread({
            try {
                restartEncoder(negotiated)
            } catch (e: Throwable) {
                Log.d("Taily", "encoder codec restart failed: ${e.message}")
            } finally {
                restartingEncoder = false
            }
        }, "taily-codec-sync").start()
    }

    /** Recreate only the MediaCodec encoder (MediaProjection stays alive). */
    private fun restartEncoder(codec: String) {
        synchronized(encoderLock) {
            if (!running) return
            val mp = projection ?: return
            encoder?.stop()
            if (!running || projection !== mp) return
            val caps = JSONObject(capsJson).put("codec", codec)
            val enc = ScreenCaptureEncoder(this, mp, caps)
            enc.start()
            if (!running || projection !== mp) {
                enc.stop()
                return
            }
            encoder = enc
            requestedCodec = codec
            Log.d("Taily", "encoder restarted with codec $codec (actual ${enc.codecName})")
            notificationManager().notify(
                NOTIF_ID,
                buildNotification("Streaming ${enc.codecName.uppercase()} ${enc.width}x${enc.height}")
            )
        }
    }

    private fun stopCapture() {
        codecSyncHandler.removeCallbacks(codecSyncTicker)
        synchronized(encoderLock) {
            if (running) {
                running = false
                runCatching { TailyHost.nativeStop() }
            }
            encoder?.stop()
            encoder = null
            val mp = projection
            projection = null
            if (mp != null) {
                runCatching { mp.unregisterCallback(projectionCallback) }
                runCatching { mp.stop() }
            }
        }
    }

    private fun createChannel() {
        if (Build.VERSION.SDK_INT >= 26) {
            val channel = NotificationChannel(
                CHANNEL_ID,
                getString(R.string.notification_channel),
                NotificationManager.IMPORTANCE_LOW
            )
            notificationManager().createNotificationChannel(channel)
        }
    }

    private fun notificationManager(): NotificationManager =
        getSystemService(NotificationManager::class.java)

    private fun startForegroundCompat(notification: Notification) {
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(
                NOTIF_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
            )
        } else {
            startForeground(NOTIF_ID, notification)
        }
    }

    private fun buildNotification(text: String = getString(R.string.notification_text)): Notification {
        val open = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        val stop = PendingIntent.getService(
            this,
            1,
            Intent(this, HostService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )
        val builder = if (Build.VERSION.SDK_INT >= 26) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        @Suppress("DEPRECATION")
        val stopAction = Notification.Action.Builder(
            android.R.drawable.ic_menu_close_clear_cancel,
            "Stop",
            stop
        ).build()
        return builder
            .setSmallIcon(android.R.drawable.stat_sys_upload)
            .setContentTitle(getString(R.string.notification_title))
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .addAction(stopAction)
            .build()
    }
}
