package net.taily

import android.Manifest
import android.app.Activity
import android.app.DownloadManager
import android.content.BroadcastReceiver
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.InputType
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import org.json.JSONObject
import android.widget.Toast

/** Phone UI: status + host URL/token fields + Start (MediaProjection consent). */
class MainActivity : Activity() {
    private lateinit var statusView: TextView
    private lateinit var portField: EditText
    private lateinit var tokenField: EditText
    private lateinit var startButton: Button
    private lateinit var stopButton: Button
    private lateinit var copyButton: Button
    private lateinit var shareButton: Button
    private lateinit var hostUrlView: TextView
    private lateinit var updateStatus: TextView
    private lateinit var updateButton: Button

    private val handler = Handler(Looper.getMainLooper())
    private var runningShown: Boolean? = null
    private var latestRelease: UpdateChecker.Release? = null
    private var askedInstallPermission = false
    private var receiverRegistered = false

    private val refreshTicker = object : Runnable {
        override fun run() {
            refreshStatus()
            refreshHostUi()
            handler.postDelayed(this, 500)
        }
    }

    private val downloadReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val id = intent.getLongExtra(DownloadManager.EXTRA_DOWNLOAD_ID, -1L)
            if (id == UpdateChecker.pendingDownloadId(this@MainActivity)) {
                tryInstallDownloaded()
            }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val layout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 48, 48, 48)
        }
        val title = TextView(this).apply {
            text = "Taily host"
            textSize = 22f
        }
        portField = EditText(this).apply {
            hint = "Host port"
            inputType = InputType.TYPE_CLASS_NUMBER
            setText(HostControl.DEFAULT_PORT.toString())
        }
        tokenField = EditText(this).apply {
            hint = "Access token (optional)"
            inputType = InputType.TYPE_CLASS_TEXT
        }
        statusView = TextView(this).apply {
            textSize = 14f
            setPadding(0, 24, 0, 24)
        }
        startButton = Button(this).apply {
            text = "Start host"
            setOnClickListener {
                requestNotificationPermission()
                HostControl.requestProjection(this@MainActivity)
            }
        }
        stopButton = Button(this).apply {
            text = "Stop host"
            setTextColor(Color.WHITE)
            setBackgroundColor(Color.parseColor("#B3261E"))
            visibility = View.GONE
            setOnClickListener {
                HostControl.stopService(this@MainActivity)
                statusView.postDelayed({ refreshStatus(); refreshHostUi() }, 300)
            }
        }
        copyButton = Button(this).apply {
            text = "Copy"
            visibility = View.GONE
            setOnClickListener { copyHostUrl() }
        }
        shareButton = Button(this).apply {
            text = "Share"
            visibility = View.GONE
            setOnClickListener { shareHostUrl() }
        }
        val hostRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
        }
        listOf<View>(stopButton, startButton, copyButton, shareButton)
            .forEach { hostRow.addView(it) }
        hostUrlView = TextView(this).apply {
            textSize = 14f
            setPadding(0, 8, 0, 8)
            visibility = View.GONE
        }
        val accessibility = Button(this).apply {
            text = "Enable Accessibility input"
            setOnClickListener {
                startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
            }
        }
        updateStatus = TextView(this).apply {
            textSize = 14f
            setPadding(0, 16, 0, 4)
        }
        val checkUpdates = Button(this).apply {
            text = "Check updates"
            setOnClickListener { checkForUpdates() }
        }
        updateButton = Button(this).apply {
            visibility = View.GONE
            setOnClickListener { downloadAndInstallUpdate() }
        }
        listOf<View>(
            title, portField, tokenField, statusView, hostRow, hostUrlView,
            accessibility, checkUpdates, updateStatus, updateButton
        ).forEach { layout.addView(it) }
        setContentView(layout)
        requestNotificationPermission()
        refreshStatus()
        refreshHostUi()
        val filter = IntentFilter(DownloadManager.ACTION_DOWNLOAD_COMPLETE)
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(downloadReceiver, filter, Context.RECEIVER_EXPORTED)
        } else {
            registerReceiver(downloadReceiver, filter)
        }
        receiverRegistered = true
    }

    override fun onResume() {
        super.onResume()
        refreshStatus()
        refreshHostUi()
        handler.post(refreshTicker)
        tryInstallDownloaded()
    }

    override fun onPause() {
        super.onPause()
        handler.removeCallbacks(refreshTicker)
    }

    override fun onDestroy() {
        super.onDestroy()
        handler.removeCallbacks(refreshTicker)
        if (receiverRegistered) {
            runCatching { unregisterReceiver(downloadReceiver) }
            receiverRegistered = false
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == HostControl.REQ_PROJECTION && resultCode == RESULT_OK && data != null) {
            val port = portField.text.toString().toIntOrNull()?.coerceIn(1, 65535)
                ?: HostControl.DEFAULT_PORT
            val token = tokenField.text.toString().trim()
            HostControl.startService(this, resultCode, data, port, token)
            statusView.text = "Starting host on http://${HostControl.localIpv4()}:$port ..."
            statusView.postDelayed({ refreshStatus() }, 800)
        }
    }

    private fun hostUrl(): String = "http://${HostControl.localIpv4()}:${portField.text}"

    private fun refreshHostUi() {
        val running = HostService.running
        if (running == runningShown) return
        val wasRunning = runningShown
        runningShown = running
        if (running) {
            stopButton.visibility = View.VISIBLE
            startButton.isEnabled = false
            startButton.alpha = 0.4f
            copyButton.visibility = View.VISIBLE
            shareButton.visibility = View.VISIBLE
            hostUrlView.text = hostUrl()
            hostUrlView.visibility = View.VISIBLE
            portField.isEnabled = false
            tokenField.isEnabled = false
            if (wasRunning == false && startButton.isFocused) stopButton.requestFocus()
        } else {
            stopButton.visibility = View.GONE
            startButton.isEnabled = true
            startButton.alpha = 1f
            copyButton.visibility = View.GONE
            shareButton.visibility = View.GONE
            hostUrlView.visibility = View.GONE
            portField.isEnabled = true
            tokenField.isEnabled = true
            if (wasRunning == true && stopButton.isFocused) startButton.requestFocus()
        }
    }

    private fun copyHostUrl() {
        val url = hostUrl()
        val cm = getSystemService(ClipboardManager::class.java)
        cm.setPrimaryClip(ClipData.newPlainText("Taily host URL", url))
        Toast.makeText(this, "Copied $url", Toast.LENGTH_SHORT).show()
    }

    private fun shareHostUrl() {
        val url = hostUrl()
        val share = Intent(Intent.ACTION_SEND).apply {
            type = "text/plain"
            putExtra(Intent.EXTRA_TEXT, url)
        }
        startActivity(Intent.createChooser(share, "Share host URL"))
    }

    private fun checkForUpdates() {
        val current = UpdateChecker.currentVersion(this)
        updateButton.visibility = View.GONE
        updateStatus.text = "Checking updates..."
        Thread {
            val release = UpdateChecker.fetchLatest()
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (release == null) {
                    updateStatus.text = "Offline"
                    return@runOnUiThread
                }
                if (UpdateChecker.isNewer(release.version, current)) {
                    latestRelease = release
                    updateStatus.text = "Update available: ${release.tag}"
                    if (release.apkUrl.isNotEmpty()) {
                        updateButton.text = "Update to v${release.version}"
                        updateButton.visibility = View.VISIBLE
                    } else {
                        updateStatus.text = "Update available: ${release.tag} (no APK asset)"
                    }
                } else {
                    latestRelease = null
                    updateStatus.text = "Up to date (v$current)"
                }
            }
        }.start()
    }

    private fun downloadAndInstallUpdate() {
        val release = latestRelease ?: return
        if (release.apkUrl.isEmpty()) return
        askedInstallPermission = false
        runCatching { UpdateChecker.enqueueApkDownload(this, release) }
            .onSuccess {
                updateStatus.text = "Downloading ${release.apkName}..."
                if (!UpdateChecker.canInstall(this)) {
                    askedInstallPermission = true
                    UpdateChecker.openInstallPermission(this)
                }
            }
            .onFailure { updateStatus.text = "Download failed: ${it.message}" }
    }

    private fun tryInstallDownloaded() {
        val id = UpdateChecker.pendingDownloadId(this)
        val uri = UpdateChecker.completedDownloadUri(this, id) ?: return
        if (!UpdateChecker.canInstall(this)) {
            updateStatus.text = "Allow installs from Taily, then return"
            if (!askedInstallPermission) {
                askedInstallPermission = true
                UpdateChecker.openInstallPermission(this)
            }
            return
        }
        UpdateChecker.clearPendingDownload(this)
        updateStatus.text = if (UpdateChecker.launchInstaller(this, uri)) {
            "Installing update..."
        } else {
            "Could not open installer"
        }
    }

    private fun refreshStatus() {
        val ip = HostControl.localIpv4()
        val accessibility = if (HostControl.accessibilityEnabled(this)) "enabled" else "NOT enabled"
        val host = runCatching {
            TailyHost.nativeStatus()
        }.getOrElse { "libtaily_android.so not loaded (${it.javaClass.simpleName})" }
        val error = HostService.lastError?.let { "\nlast error: $it" } ?: ""
        val dump = runCatching { JSONObject(host) }.getOrNull()
        val version = dump?.optString("version")?.takeIf { it.isNotEmpty() } ?: "?"
        val bindIp = if (dump != null && !dump.isNull("bindIp")) dump.optString("bindIp") else null
        val ifaces = dump?.optJSONArray("ifaces")?.let { arr ->
            (0 until arr.length()).joinToString(",") { arr.optString(it) }
        } ?: ""
        val urlIp = bindIp?.takeIf { it.isNotEmpty() && it != "0.0.0.0" } ?: ip
        statusView.text =
            "Taily v$version | host http://$urlIp:${portField.text}\n" +
            "bound IP: ${bindIp ?: "loopback (none selected)"} | ifaces: [$ifaces]\n" +
            "Accessibility: $accessibility\n" +
            "Host: $host$error"
    }

    private fun requestNotificationPermission() {
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 7)
        }
    }
}
