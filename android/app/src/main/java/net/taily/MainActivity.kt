package net.taily

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.text.InputType
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView

/** Phone UI: status + host URL/token fields + Start (MediaProjection consent). */
class MainActivity : Activity() {
    private lateinit var statusView: TextView
    private lateinit var portField: EditText
    private lateinit var tokenField: EditText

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
        val start = Button(this).apply {
            text = "Start host"
            setOnClickListener {
                requestNotificationPermission()
                HostControl.requestProjection(this@MainActivity)
            }
        }
        val stop = Button(this).apply {
            text = "Stop host"
            setOnClickListener {
                HostControl.stopService(this@MainActivity)
                statusView.postDelayed({ refreshStatus() }, 300)
            }
        }
        val accessibility = Button(this).apply {
            text = "Enable Accessibility input"
            setOnClickListener {
                startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
            }
        }
        listOf<View>(title, portField, tokenField, statusView, start, stop, accessibility)
            .forEach { layout.addView(it) }
        setContentView(layout)
        requestNotificationPermission()
        refreshStatus()
    }

    override fun onResume() {
        super.onResume()
        refreshStatus()
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == HostControl.REQ_PROJECTION && resultCode == RESULT_OK && data != null) {
            val port = portField.text.toString().toIntOrNull()?.coerceIn(1, 65535)
                ?: HostControl.DEFAULT_PORT
            val token = tokenField.text.toString().trim()
            HostControl.startService(this, resultCode, data, port, token)
            statusView.text = "Starting host on http://${HostControl.localIpv4()}:$port ..."
        }
    }

    private fun refreshStatus() {
        val ip = HostControl.localIpv4()
        val accessibility = if (HostControl.accessibilityEnabled(this)) "enabled" else "NOT enabled"
        val host = runCatching {
            TailyHost.nativeStatus()
        }.getOrElse { "libtaily_android.so not loaded (${it.javaClass.simpleName})" }
        val error = HostService.lastError?.let { "\nlast error: $it" } ?: ""
        statusView.text =
            "Host URL: http://$ip:${portField.text}\n" +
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
