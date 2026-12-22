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
            .put("codec", "h264") // H.264 default (widest interop); HEVC still configurable
            .put("capturePipeline", "surface") // zero-copy VirtualDisplay → MediaCodec input surface ("cpu" = reference)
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

    /**
     * Non-loopback IPv4s from `NetworkInterface` (no Android permission needed).
     * Non-link-local addresses first; empty list means enumeration failed or
     * the device is loopback-only.
     */
    fun localIpv4s(): List<String> {
        val siteLocal = ArrayList<String>()
        val linkLocal = ArrayList<String>()
        try {
            val ifaces = NetworkInterface.getNetworkInterfaces() ?: return emptyList()
            for (iface in ifaces.toList()) {
                try {
                    if (!iface.isUp || iface.isLoopback) continue
                    for (addr in iface.inetAddresses.toList()) {
                        if (addr !is Inet4Address || addr.isLoopbackAddress) continue
                        val host = addr.hostAddress ?: continue
                        if (addr.isLinkLocalAddress) linkLocal.add(host) else siteLocal.add(host)
                    }
                } catch (_: SocketException) {
                }
            }
        } catch (_: SocketException) {
        }
        return if (siteLocal.isNotEmpty()) siteLocal else linkLocal
    }

    /** Best non-loopback IPv4, or `"0.0.0.0"` when none was found. */
    fun localIpv4(): String = localIpv4s().firstOrNull() ?: "0.0.0.0"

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
