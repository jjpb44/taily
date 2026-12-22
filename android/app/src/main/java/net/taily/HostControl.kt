package net.taily

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.provider.Settings
import org.json.JSONObject
import java.net.Inet4Address
import java.net.NetworkInterface
import java.net.SocketException

/** Shared Activity helpers: MediaProjection consent + starting the host service. */
object HostControl {
    const val REQ_PROJECTION = 4101
    const val DEFAULT_PORT = 8080

    fun requestProjection(activity: Activity) {
        val mpm = activity.getSystemService(MediaProjectionManager::class.java)
        activity.startActivityForResult(mpm.createScreenCaptureIntent(), REQ_PROJECTION)
    }

    fun startService(activity: Activity, resultCode: Int, data: Intent, port: Int, token: String) {
        val caps = JSONObject()
            .put("port", port)
            .put("token", token)
            .put("codec", "h265") // HEVC preferred, H.264 fallback chosen by encoder
            .put("maxFps", 30)
            .put("maxBitrateMbps", 10)
            .put("audio", false)
            .toString()
        val intent = Intent(activity, HostService::class.java)
            .setAction(HostService.ACTION_START)
            .putExtra(HostService.EXTRA_RESULT_CODE, resultCode)
            .putExtra(HostService.EXTRA_RESULT_DATA, data)
            .putExtra(HostService.EXTRA_CAPS, caps)
        if (Build.VERSION.SDK_INT >= 26) {
            activity.startForegroundService(intent)
        } else {
            activity.startService(intent)
        }
    }

    fun stopService(context: Context) {
        context.startService(Intent(context, HostService::class.java).setAction(HostService.ACTION_STOP))
    }

    fun localIpv4(): String {
        try {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return "0.0.0.0"
            for (iface in ifaces.toList()) {
                if (!iface.isUp || iface.isLoopback) continue
                for (addr in iface.inetAddresses.toList()) {
                    if (addr is Inet4Address && !addr.isLoopbackAddress) {
                        return addr.hostAddress ?: continue
                    }
                }
            }
        } catch (_: SocketException) {
        }
        return "0.0.0.0"
    }

    fun accessibilityEnabled(context: Context): Boolean {
        val enabled = Settings.Secure.getString(
            context.contentResolver,
            Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES
        ) ?: return false
        val full = "${context.packageName}/${AccessibilityInputService::class.java.name}"
        val short = "${context.packageName}/.AccessibilityInputService"
        return enabled.split(':').any {
            it.equals(full, ignoreCase = true) || it.equals(short, ignoreCase = true)
        }
    }
}
