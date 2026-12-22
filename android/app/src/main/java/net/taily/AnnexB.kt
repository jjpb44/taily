package net.taily

/** AVCC (4-byte length-prefixed NALs from MediaCodec) → Annex-B conversion. */
object AnnexB {
    private val START_CODE = byteArrayOf(0, 0, 0, 1)

    /**
     * Converts a MediaCodec output access unit to Annex-B. Accepts either
     * 4-byte length-prefixed NALs (AVCC, some devices) or already Annex-B
     * start-coded output (most encoders, including the emulator's c2 encoder).
     */
    fun toAnnexB(data: ByteArray, offset: Int, length: Int): ByteArray {
        if (length <= 0) return ByteArray(0)
        if (hasStartCode(data, offset, length)) {
            val out = ByteArray(length)
            System.arraycopy(data, offset, out, 0, length)
            return out
        }
        val out = java.io.ByteArrayOutputStream(length + 32)
        var pos = offset
        val end = offset + length
        var parsedAny = false
        while (pos + 4 <= end) {
            val len = ((data[pos].toInt() and 0xFF) shl 24) or
                ((data[pos + 1].toInt() and 0xFF) shl 16) or
                ((data[pos + 2].toInt() and 0xFF) shl 8) or
                (data[pos + 3].toInt() and 0xFF)
            if (len <= 0 || pos + 4 + len > end) break
            out.write(START_CODE)
            out.write(data, pos + 4, len)
            pos += 4 + len
            parsedAny = true
        }
        if (!parsedAny) {
            out.write(START_CODE)
            out.write(data, offset, length)
        }
        return out.toByteArray()
    }

    private fun hasStartCode(data: ByteArray, offset: Int, length: Int): Boolean {
        if (length >= 4 && data[offset].toInt() == 0 && data[offset + 1].toInt() == 0 &&
            data[offset + 2].toInt() == 0 && data[offset + 3].toInt() == 1
        ) {
            return true
        }
        return length >= 3 && data[offset].toInt() == 0 && data[offset + 1].toInt() == 0 &&
            data[offset + 2].toInt() == 1
    }

    /** Ensures `data` (e.g. csd-0/csd-1) carries Annex-B start codes. */
    fun ensureStartCodes(data: ByteArray): ByteArray {
        if (data.size >= 4 && data[0].toInt() == 0 && data[1].toInt() == 0 && data[2].toInt() == 0 && data[3].toInt() == 1) {
            return data
        }
        if (data.size >= 3 && data[0].toInt() == 0 && data[1].toInt() == 0 && data[2].toInt() == 1) {
            return data
        }
        return START_CODE + data
    }

    fun concat(a: ByteArray, b: ByteArray): ByteArray {
        val out = ByteArray(a.size + b.size)
        System.arraycopy(a, 0, out, 0, a.size)
        System.arraycopy(b, 0, out, a.size, b.size)
        return out
    }
}
