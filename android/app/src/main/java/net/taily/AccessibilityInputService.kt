package net.taily

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.graphics.Path
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.KeyEvent
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import java.lang.reflect.Method

/**
 * Rootless input injection via AccessibilityService.
 *
 * - Tap / swipe / drag: `dispatchGesture` from MouseMove + MouseButton sequences.
 * - D-pad: best-effort hidden `dispatchKeyEvent` reflection, with swipe-gesture
 *   fallback; Back/Home/Recents use `performGlobalAction`.
 * - Text: ACTION_SET_TEXT on the focused node.
 *
 * Enabled manually: Settings → Accessibility → Taily input → On.
 */
class AccessibilityInputService : AccessibilityService() {
    private val main = Handler(Looper.getMainLooper())
    private var lastX = 0f
    private var lastY = 0f
    private var buttonDown = false
    private var moved = false
    private var upPending = false
    private var activeStroke: GestureDescription.StrokeDescription? = null
    private var gestureBusy = false

    private val hiddenDispatchKey: Method? by lazy {
        try {
            AccessibilityService::class.java
                .getDeclaredMethod("dispatchKeyEvent", KeyEvent::class.java)
                .also { it.isAccessible = true }
        } catch (_: Throwable) {
            null
        }
    }

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
        InputDispatch.handler = { ev -> main.post { handle(ev) } }
    }

    override fun onDestroy() {
        if (instance === this) {
            instance = null
            InputDispatch.handler = null
        }
        super.onDestroy()
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}
    override fun onInterrupt() {}

    private fun handle(ev: InputEvent) {
        runCatching { TailyHost.nativeNoteInputApplied() }
        when (ev) {
            is InputEvent.MouseMove -> {
                lastX = ev.x.toFloat()
                lastY = ev.y.toFloat()
                if (buttonDown) {
                    moved = true
                    continueDrag()
                }
            }
            is InputEvent.MouseButton -> when (ev.btn) {
                0 -> if (ev.down) startPress() else endPress()
                1 -> performGlobalAction(GLOBAL_ACTION_HOME)
                2 -> performGlobalAction(GLOBAL_ACTION_BACK)
                else -> {}
            }
            is InputEvent.Wheel -> swipe(lastX, lastY, lastX, lastY + if (ev.dy > 0) -180f else 180f, 120)
            is InputEvent.Key -> dispatchKey(ev.code, ev.down)
            is InputEvent.Text -> setText(ev.text)
            is InputEvent.Magnify -> {}
            is InputEvent.DpadDir -> handleDpad(ev.dir)
            is InputEvent.DpadSelect -> dispatchKey(KeyEvent.KEYCODE_DPAD_CENTER, ev.down)
        }
    }

    // --- Touch: tap / swipe / drag ---

    private fun startPress() {
        buttonDown = true
        moved = false
        upPending = false
        gestureBusy = false
        val start = Path().apply { moveTo(lastX, lastY) }
        val stroke = GestureDescription.StrokeDescription(start, 0, 1, true)
        activeStroke = stroke
        gestureBusy = true
        if (!dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, main)) {
            gestureBusy = false
        }
    }

    private fun endPress() {
        buttonDown = false
        if (!moved) {
            activeStroke = null
            tap(lastX, lastY)
        } else {
            upPending = true
            continueDrag()
        }
    }

    private fun continueDrag() {
        if (gestureBusy) return
        val stroke = activeStroke ?: return
        val path = Path().apply { moveTo(lastX, lastY) }
        val continuing = !upPending
        val next = stroke.continueStroke(path, 0, 16, continuing)
        activeStroke = if (continuing) next else null
        val completed = if (upPending) {
            upPending = false
            true
        } else {
            false
        }
        gestureBusy = true
        val ok = dispatchGesture(
            GestureDescription.Builder().addStroke(next).build(),
            object : GestureResultCallback() {
                override fun onCompleted(gestureDescription: GestureDescription?) {
                    gestureBusy = false
                    if (completed) activeStroke = null else continueDrag()
                }

                override fun onCancelled(gestureDescription: GestureDescription?) {
                    gestureBusy = false
                }
            },
            main
        )
        if (!ok) gestureBusy = false
    }

    private fun tap(x: Float, y: Float) {
        val path = Path().apply { moveTo(x, y) }
        val stroke = GestureDescription.StrokeDescription(path, 0, 40)
        dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, main)
    }

    private fun swipe(x1: Float, y1: Float, x2: Float, y2: Float, durationMs: Long) {
        val path = Path().apply {
            moveTo(x1, y1)
            lineTo(x2, y2)
        }
        val stroke = GestureDescription.StrokeDescription(path, 0, durationMs)
        dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, main)
    }

    // --- D-pad / keys ---

    private fun handleDpad(dir: Int) {
        val keyCode = when (dir) {
            0 -> KeyEvent.KEYCODE_DPAD_UP
            1 -> KeyEvent.KEYCODE_DPAD_DOWN
            2 -> KeyEvent.KEYCODE_DPAD_LEFT
            3 -> KeyEvent.KEYCODE_DPAD_RIGHT
            else -> KeyEvent.KEYCODE_DPAD_CENTER
        }
        if (hiddenDispatchKey != null || dir == 4) {
            if (dir == 4) {
                dispatchKey(keyCode, true)
                dispatchKey(keyCode, false)
            } else {
                dispatchKey(keyCode, true)
                dispatchKey(keyCode, false)
            }
            return
        }
        // Fallback for devices without the hidden key-dispatch: swipe gesture.
        val cx = widthPx() / 2f
        val cy = heightPx() / 2f
        val d = 160f
        when (dir) {
            0 -> swipe(cx, cy + d, cx, cy - d, 120)
            1 -> swipe(cx, cy - d, cx, cy + d, 120)
            2 -> swipe(cx + d, cy, cx - d, cy, 120)
            3 -> swipe(cx - d, cy, cx + d, cy, 120)
            else -> tap(cx, cy)
        }
    }

    private fun dispatchKey(code: Int, down: Boolean) {
        val action = if (down) KeyEvent.ACTION_DOWN else KeyEvent.ACTION_UP
        val ev = KeyEvent(action, code)
        val m = hiddenDispatchKey
        if (m != null) {
            try {
                m.invoke(this, ev)
                return
            } catch (_: Throwable) {
            }
        }
        if (down) {
            when (code) {
                KeyEvent.KEYCODE_BACK -> performGlobalAction(GLOBAL_ACTION_BACK)
                KeyEvent.KEYCODE_HOME -> performGlobalAction(GLOBAL_ACTION_HOME)
                KeyEvent.KEYCODE_APP_SWITCH -> performGlobalAction(GLOBAL_ACTION_RECENTS)
            }
        }
    }

    // --- Text ---

    private fun setText(text: String) {
        val root = rootInActiveWindow ?: return
        val node = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
            ?: root.findFocus(AccessibilityNodeInfo.FOCUS_ACCESSIBILITY)
            ?: return
        val args = Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
        }
        node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
    }

    private fun widthPx(): Int = resources.displayMetrics.widthPixels
    private fun heightPx(): Int = resources.displayMetrics.heightPixels

    companion object {
        @Volatile
        var instance: AccessibilityInputService? = null
            private set
    }
}
