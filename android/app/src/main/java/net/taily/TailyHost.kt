package net.taily

import java.nio.ByteBuffer

/**
 * JNI facade for the Rust `taily-android` crate (`libtaily_android.so`).
 *
 * Methods map 1:1 to `android/rust/src/jni_bridge.rs`.
 */
object TailyHost {
    init {
        System.loadLibrary("taily_android")
    }

    /** Starts the Rust host (str0m session + HTTP signaling). 0 = ok, negative = error. */
    external fun nativeStart(capsJson: String): Int

    external fun nativeStop()

    /** Raw RGBA_8888 frame from MediaProjection (direct ByteBuffer). */
    external fun nativePushFrame(buffer: ByteBuffer, width: Int, height: Int, stride: Int): Int

    /** Encoded Annex-B access unit from MediaCodec. */
    external fun nativePushEncoded(nals: ByteArray, isKeyframe: Boolean): Int

    external fun nativeTakeKeyframeRequest(): Boolean

    /** Count one input event handled by `AccessibilityInputService` (`inputApplied` in status). */
    external fun nativeNoteInputApplied()

    /** JSON status: {ok, version, addr, bindIp, ifaces, sessions, connected, rawFrames, encodedFrames, inputEvents, inputApplied, codec, auth}. */
    external fun nativeStatus(): String

    /** Called from Rust for each decoded InputEvent (wire bytes per taily-core). */
    @JvmStatic
    fun nativeOnInput(eventBytes: ByteArray) {
        InputDispatch.dispatch(eventBytes)
    }
}

/** Routes decoded input events to the AccessibilityService. */
object InputDispatch {
    @Volatile
    var handler: ((InputEvent) -> Unit)? = null

    fun dispatch(bytes: ByteArray) {
        val ev = InputEventCodec.decode(bytes) ?: return
        handler?.invoke(ev)
    }
}
