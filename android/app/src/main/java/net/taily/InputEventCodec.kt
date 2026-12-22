package net.taily

import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Input events mirroring `taily_core::input::InputEvent`. */
sealed class InputEvent {
    data class MouseMove(val x: Int, val y: Int) : InputEvent()
    data class MouseButton(val btn: Int, val down: Boolean) : InputEvent()
    data class Wheel(val dx: Float, val dy: Float) : InputEvent()
    data class Key(val code: Int, val down: Boolean) : InputEvent()
    data class Text(val text: String) : InputEvent()
    data class Magnify(val delta: Float) : InputEvent()
    /** 0 up, 1 down, 2 left, 3 right, 4 center. */
    data class DpadDir(val dir: Int) : InputEvent()
    data class DpadSelect(val down: Boolean) : InputEvent()
}

/**
 * Decoder for the binary wire framing in `core/src/input.rs` (little-endian,
 * upstream TailRemote compatible, opcodes 0x20/0x21 are Taily D-pad extensions).
 */
object InputEventCodec {
    private const val OP_MOUSE_MOVE = 0x01
    private const val OP_MOUSE_DOWN = 0x02
    private const val OP_MOUSE_UP = 0x03
    private const val OP_WHEEL = 0x04
    private const val OP_KEY_DOWN = 0x05
    private const val OP_KEY_UP = 0x06
    private const val OP_TEXT = 0x07
    private const val OP_MAGNIFY = 0x08
    private const val OP_DPAD_DIR = 0x20
    private const val OP_DPAD_SELECT = 0x21

    fun decode(bytes: ByteArray): InputEvent? = runCatching {
        val bb = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        val op = bb.get().toInt() and 0xFF
        when (op) {
            OP_MOUSE_MOVE -> {
                bb.get()                     // mods
                val x = bb.short.toInt() and 0xFFFF
                val y = bb.short.toInt() and 0xFFFF
                bb.int                       // seq
                InputEvent.MouseMove(x, y)
            }
            OP_MOUSE_DOWN, OP_MOUSE_UP -> {
                bb.get()                     // mods
                val btn = bb.get().toInt() and 0xFF
                bb.short                     // x
                bb.short                     // y
                bb.int                       // seq
                InputEvent.MouseButton(btn, op == OP_MOUSE_DOWN)
            }
            OP_WHEEL -> {
                bb.get()                     // mods
                bb.get()                     // flags
                bb.short                     // x
                bb.short                     // y
                val dx = bb.float
                val dy = bb.float
                InputEvent.Wheel(dx, dy)
            }
            OP_KEY_DOWN, OP_KEY_UP -> {
                bb.get()                     // mods
                bb.get()                     // repeat
                val len = bb.get().toInt() and 0xFF
                if (len == 4) {
                    val code = bb.int
                    InputEvent.Key(code, op == OP_KEY_DOWN)
                } else {
                    null
                }
            }
            OP_TEXT -> {
                val len = bb.short.toInt() and 0xFFFF
                val raw = ByteArray(len)
                bb.get(raw)
                InputEvent.Text(String(raw, Charsets.UTF_8))
            }
            OP_MAGNIFY -> {
                bb.get()                     // phase
                bb.get()                     // hasPos
                bb.short                     // x
                bb.short                     // y
                InputEvent.Magnify(bb.float)
            }
            OP_DPAD_DIR -> InputEvent.DpadDir(bb.get().toInt() and 0xFF)
            OP_DPAD_SELECT -> InputEvent.DpadSelect(bb.get().toInt() != 0)
            else -> null
        }
    }.getOrNull()
}
