package net.taily

import android.app.DownloadManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL

/** GitHub release update check + APK download/install helpers (org.json, no extra deps). */
object UpdateChecker {
    const val RELEASES_URL = "https://api.github.com/repos/jjpb44/taily/releases/latest"
    const val FALLBACK_VERSION = "0.1.1"
    private const val PREF_DOWNLOAD_ID = "taily_update_download_id"
    private const val PREFS = "taily_update"

    data class Release(val tag: String, val version: String, val apkUrl: String, val apkName: String)

    fun currentVersion(context: Context): String = runCatching {
        @Suppress("DEPRECATION")
        context.packageManager.getPackageInfo(context.packageName, 0).versionName
    }.getOrNull()?.takeIf { it.isNotBlank() } ?: FALLBACK_VERSION

    /** Fetches the latest release synchronously; returns null on any network/parse failure. */
    fun fetchLatest(): Release? {
        var conn: HttpURLConnection? = null
        return try {
            conn = (URL(RELEASES_URL).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 8000
                readTimeout = 8000
                setRequestProperty("Accept", "application/vnd.github+json")
                setRequestProperty("User-Agent", "Taily-Android")
            }
            if (conn.responseCode !in 200..299) return null
            val body = conn.inputStream.bufferedReader().use { it.readText() }
            val json = JSONObject(body)
            val tag = json.optString("tag_name").trim()
            if (tag.isEmpty()) return null
            val version = tag.removePrefix("v").removePrefix("V")
            var apkUrl = ""
            var apkName = ""
            val assets = json.optJSONArray("assets")
            if (assets != null) {
                var bestScore = -1
                for (i in 0 until assets.length()) {
                    val a = assets.optJSONObject(i) ?: continue
                    val name = a.optString("name")
                    val url = a.optString("browser_download_url")
                    if (url.isEmpty() || !matchesApk(name)) continue
                    val score = if (name.contains("arm64", ignoreCase = true)) 2 else 1
                    if (score > bestScore) {
                        bestScore = score
                        apkName = name
                        apkUrl = url
                    }
                }
            }
            Release(tag, version, apkUrl, apkName)
        } catch (_: Throwable) {
            null
        } finally {
            conn?.disconnect()
        }
    }

    private fun matchesApk(name: String): Boolean {
        val lower = name.lowercase()
        return lower.contains("taily") && lower.endsWith(".apk")
    }

    /** True when [remote] (e.g. "0.2.0") is strictly newer than [current]. */
    fun isNewer(remote: String, current: String): Boolean {
        val r = parseVersion(remote)
        val c = parseVersion(current)
        for (i in 0 until maxOf(r.size, c.size)) {
            val a = r.getOrElse(i) { 0 }
            val b = c.getOrElse(i) { 0 }
            if (a != b) return a > b
        }
        return false
    }

    private fun parseVersion(v: String): List<Int> =
        v.trim().removePrefix("v").removePrefix("V")
            .split('.', '-', '+')
            .map { seg -> seg.takeWhile { it.isDigit() }.toIntOrNull() ?: 0 }

    fun enqueueApkDownload(context: Context, release: Release): Long {
        val dm = context.getSystemService(DownloadManager::class.java)
        val request = DownloadManager.Request(Uri.parse(release.apkUrl))
            .setTitle("Taily ${release.tag}")
            .setDescription("Downloading update...")
            .setMimeType("application/vnd.android.package-archive")
            .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
        val id = dm.enqueue(request)
        prefs(context).edit().putLong(PREF_DOWNLOAD_ID, id).apply()
        return id
    }

    fun pendingDownloadId(context: Context): Long =
        prefs(context).getLong(PREF_DOWNLOAD_ID, -1L)

    fun clearPendingDownload(context: Context) {
        prefs(context).edit().remove(PREF_DOWNLOAD_ID).apply()
    }

    /** Returns the content URI if the download finished successfully, else null. */
    fun completedDownloadUri(context: Context, downloadId: Long): Uri? {
        if (downloadId < 0) return null
        val dm = context.getSystemService(DownloadManager::class.java)
        return runCatching {
            dm.query(DownloadManager.Query().setFilterById(downloadId)).use { cursor ->
                if (!cursor.moveToFirst()) return null
                val status = cursor.getInt(cursor.getColumnIndexOrThrow(DownloadManager.COLUMN_STATUS))
                if (status != DownloadManager.STATUS_SUCCESSFUL) return null
                dm.getUriForDownloadedFile(downloadId)
            }
        }.getOrNull()
    }

    fun canInstall(context: Context): Boolean =
        Build.VERSION.SDK_INT < 26 || context.packageManager.canRequestPackageInstalls()

    fun openInstallPermission(context: Context) {
        if (Build.VERSION.SDK_INT >= 26) {
            val intent = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${context.packageName}")
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            runCatching { context.startActivity(intent) }
        }
    }

    /** Fires the system package installer for a downloaded APK content URI. */
    fun launchInstaller(context: Context, apkUri: Uri): Boolean {
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(apkUri, "application/vnd.android.package-archive")
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        return runCatching { context.startActivity(intent); true }.getOrDefault(false)
    }

    private fun prefs(context: Context) =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
}
