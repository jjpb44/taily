package net.taily

/** AVCC (4-byte length-prefixed NALs from MediaCodec) → Annex-B conversion. */
object AnnexB {
    private val START_CODE = byteArrayOf(0, 0, 0, 1)

    /** Converts a MediaCodec output access unit to Annex-B; falls back to prefixing a start code. */
    fun toAnnexB(data: ByteArray, offset: Int, length: Int): ByteArray {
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
