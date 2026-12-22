package net.taily

import android.content.Context
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.Image
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.DisplayMetrics
import android.util.Log
import android.view.Surface
import android.view.WindowManager
import org.json.JSONObject
import java.nio.ByteOrder

/**
 * MediaProjection → MediaCodec H.264 default (HEVC opt-in, hardware preferred)
 * → Annex-B NALs → `TailyHost.nativePushEncoded`.
 *
 * Two capture pipelines, selected by caps JSON `"capturePipeline"`:
 * - `"surface"` (default): VirtualDisplay renders straight into the encoder's
 *   input Surface (`createInputSurface()`), GPU-composed, zero CPU copy and no
 *   manual colorspace conversion (encoder emits BT.709).
 * - `"cpu"`: VirtualDisplay → ImageReader RGBA_8888 → CPU RGBA→I420 loop →
 *   MediaCodec input image. Kept as the test reference path.
 *
 * All encoding stays Kotlin-side; Rust never re-encodes.
 */
class ScreenCaptureEncoder(
    private val context: Context,
    private val projection: MediaProjection,
    private val caps: JSONObject
) {
    var width: Int = 0
        private set
    var height: Int = 0
        private set
    /** Actual codec in use: `"h265"` or `"h264"`. */
    var codecName: String = "h264"
        private set
    /** Actual pipeline in use: `"surface"` or `"cpu"`. */
    var capturePipeline: String = "surface"
        private set

    private var virtualDisplay: VirtualDisplay? = null
    private var imageReader: ImageReader? = null
    private var inputSurface: Surface? = null
    private var codec: MediaCodec? = null
    private var inputThread: HandlerThread? = null
    private var inputHandler: Handler? = null
    private var outputThread: Thread? = null
    @Volatile
    private var running = false
    private var csd: ByteArray? = null
    private val bufferInfo = MediaCodec.BufferInfo()

    fun start() {
        val wm = context.getSystemService(WindowManager::class.java)
        val metrics = DisplayMetrics()
        @Suppress("DEPRECATION")
        wm.defaultDisplay.getRealMetrics(metrics)
        width = metrics.widthPixels
        height = metrics.heightPixels
        val fps = caps.optInt("maxFps", 30).coerceAtLeast(1)
        val bitrate = caps.optInt("maxBitrateMbps", 10).coerceAtLeast(1) * 1_000_000
        val preferHevc = caps.optString("codec", "h264").lowercase().let { it == "h265" || it == "hevc" }
        capturePipeline = if (caps.optString("capturePipeline", "surface").equals("cpu", ignoreCase = true)) {
            "cpu"
        } else {
            "surface"
        }

        if (capturePipeline == "surface") {
            try {
                startSurfacePipeline(preferHevc, fps, bitrate, metrics)
                return
            } catch (e: Throwable) {
                Log.w("Taily", "surface capture failed, falling back to cpu: ${e.message}")
                releaseCodec()
                imageReader?.close()
                imageReader = null
                inputSurface?.release()
                inputSurface = null
                capturePipeline = "cpu"
            }
        }
        startCpuPipeline(preferHevc, fps, bitrate, metrics)
    }

    private fun startSurfacePipeline(
        preferHevc: Boolean,
        fps: Int,
        bitrate: Int,
        metrics: DisplayMetrics
    ) {
        val surface = startCodec(preferHevc, fps, bitrate, surfaceInput = true)
            ?: throw IllegalStateException("createInputSurface returned null")
        inputSurface = surface
        virtualDisplay = projection.createVirtualDisplay(
            "taily-capture",
            width,
            height,
            metrics.densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            surface,
            null,
            null
        )
        running = true
        outputThread = Thread({ drainOutput() }, "taily-encode-out").also {
            it.start()
        }
    }

    private fun startCpuPipeline(
        preferHevc: Boolean,
        fps: Int,
        bitrate: Int,
        metrics: DisplayMetrics
    ) {
        startCodec(preferHevc, fps, bitrate, surfaceInput = false)
        val reader = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 3)
        imageReader = reader
        val thread = HandlerThread("taily-capture").also { it.start() }
        inputThread = thread
        val handler = Handler(thread.looper)
        inputHandler = handler
        reader.setOnImageAvailableListener({ r -> onImageAvailable(r) }, handler)
        virtualDisplay = projection.createVirtualDisplay(
            "taily-capture",
            width,
            height,
            metrics.densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            reader.surface,
            null,
            handler
        )
        running = true
        outputThread = Thread({ drainOutput() }, "taily-encode-out").also {
            it.start()
        }
    }

    fun stop() {
        running = false
        try {
            virtualDisplay?.release()
        } catch (_: Throwable) {
        }
        virtualDisplay = null
        try {
            imageReader?.close()
        } catch (_: Throwable) {
        }
        imageReader = null
        releaseCodec()
        try {
            inputSurface?.release()
        } catch (_: Throwable) {
        }
        inputSurface = null
        outputThread?.join(500)
        outputThread = null
        inputThread?.quitSafely()
        inputThread = null
        inputHandler = null
        csd = null
    }

    private fun releaseCodec() {
        try {
            codec?.stop()
        } catch (_: Throwable) {
        }
        try {
            codec?.release()
        } catch (_: Throwable) {
        }
        codec = null
    }

    private fun startCodec(
        preferHevc: Boolean,
        fps: Int,
        bitrate: Int,
        surfaceInput: Boolean
    ): Surface? {
        val preferences = if (preferHevc) listOf("video/hevc", "video/avc") else listOf("video/avc")
        var selected: Pair<MediaCodecInfo, String>? = null
        for (mime in preferences) {
            val info = selectEncoder(mime) ?: continue
            selected = info to mime
            break
        }
        val info = selected?.first
        val mime = selected?.second ?: "video/avc"
        val enc: MediaCodec = if (info != null) {
            MediaCodec.createByCodecName(info.name)
        } else {
            MediaCodec.createEncoderByType(mime)
        }
        val format = MediaFormat.createVideoFormat(mime, width, height).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                if (surfaceInput) {
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
                } else {
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible
                }
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
        }
        enc.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        // createInputSurface() must be called after configure() and before start().
        val surface = if (surfaceInput) enc.createInputSurface() else null
        enc.start()
        codec = enc
        codecName = if (mime == "video/hevc") "h265" else "h264"
        return surface
    }

    private fun selectEncoder(mime: String): MediaCodecInfo? {
        val candidates = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter { ci ->
            ci.isEncoder && ci.supportedTypes.any { it.equals(mime, ignoreCase = true) }
        }
        return candidates.firstOrNull { it.isHardwareAccelerated } ?: candidates.firstOrNull()
    }

    private fun onImageAvailable(reader: ImageReader) {
        val image = try {
            reader.acquireLatestImage()
        } catch (_: Throwable) {
            null
        } ?: return
        try {
            if (!running) return
            encodeImage(image)
        } catch (_: Throwable) {
            // Drop a frame; keep streaming.
        } finally {
            try {
                image.close()
            } catch (_: Throwable) {
            }
        }
    }

    private fun encodeImage(image: Image) {
        val enc = codec ?: return
        val srcPlane = image.planes[0]
        val src = srcPlane.buffer
        if (src == null) return
        val rowStride = srcPlane.rowStride
        val pixelStride = srcPlane.pixelStride
        val w = width
        val h = height
        if (w <= 0 || h <= 0 || rowStride <= 0) return

        // Raw frame feed (stats/validation only in Rust; encoding stays here).
        if (src.capacity() >= rowStride * h) {
            runCatching { TailyHost.nativePushFrame(src, w, h, rowStride) }
        }

        val inputIndex = enc.dequeueInputBuffer(10_000)
        if (inputIndex < 0) return
        val inputImage = enc.getInputImage(inputIndex)
        if (inputImage == null) {
            enc.queueInputBuffer(inputIndex, 0, 0, SystemClock.elapsedRealtimeNanos() / 1000, 0)
            return
        }
        val srcOrdered = src.duplicate().order(ByteOrder.LITTLE_ENDIAN)
        val yPlane = inputImage.planes[0]
        val uPlane = inputImage.planes[1]
        val vPlane = inputImage.planes[2]
        val yBuf = yPlane.buffer
        val uBuf = uPlane.buffer
        val vBuf = vPlane.buffer
        val yRowStride = yPlane.rowStride
        val uvRowStride = uPlane.rowStride
        val uvPixelStride = uPlane.pixelStride
        val srcLimit = srcOrdered.limit()

        for (row in 0 until h) {
            val srcBase = row * rowStride
            val yBase = row * yRowStride
            for (col in 0 until w) {
                val p = srcBase + col * pixelStride
                val r: Int
                val g: Int
                val b: Int
                if (pixelStride == 4 && p + 4 <= srcLimit) {
                    val px = srcOrdered.getInt(p)
                    r = px and 0xFF
                    g = (px ushr 8) and 0xFF
                    b = (px ushr 16) and 0xFF
                } else if (p + 2 < srcLimit) {
                    r = srcOrdered.get(p).toInt() and 0xFF
                    g = srcOrdered.get(p + 1).toInt() and 0xFF
                    b = srcOrdered.get(p + 2).toInt() and 0xFF
                } else {
                    continue
                }
                val y = (((66 * r + 129 * g + 25 * b + 128) shr 8) + 16).coerceIn(16, 235)
                yBuf.put(yBase + col, y.toByte())
                if ((row and 1) == 0 && (col and 1) == 0) {
                    val u = (((-38 * r - 74 * g + 112 * b + 128) shr 8) + 128).coerceIn(16, 240)
                    val v = (((112 * r - 94 * g - 18 * b + 128) shr 8) + 128).coerceIn(16, 240)
                    val uvIndex = (row / 2) * uvRowStride + (col / 2) * uvPixelStride
                    uBuf.put(uvIndex, u.toByte())
                    vBuf.put(uvIndex, v.toByte())
                }
            }
        }
        val ptsUs = SystemClock.elapsedRealtimeNanos() / 1000
        enc.queueInputBuffer(inputIndex, 0, w * h * 3 / 2, ptsUs, 0)
    }

    private fun drainOutput() {
        while (running) {
            val enc = codec ?: break
            val index = try {
                enc.dequeueOutputBuffer(bufferInfo, 10_000)
            } catch (_: Throwable) {
                break
            }
            if (index == MediaCodec.INFO_TRY_AGAIN_LATER) {
                if (runCatching { TailyHost.nativeTakeKeyframeRequest() }.getOrDefault(false)) {
                    requestSyncFrame(enc)
                }
                continue
            }
            if (index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                captureCsd(enc.outputFormat)
                continue
            }
            if (index < 0) continue
            val flags = bufferInfo.flags
            val size = bufferInfo.size
            if (size > 0) {
                val out = enc.getOutputBuffer(index)
                if (out != null) {
                    out.position(bufferInfo.offset)
                    out.limit(bufferInfo.offset + size)
                    val raw = ByteArray(size)
                    out.get(raw)
                    if ((flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0) {
                        csd = AnnexB.ensureStartCodes(raw)
                    } else {
                        val isKey = (flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0
                        var annex = AnnexB.toAnnexB(raw, 0, raw.size)
                        if (isKey) {
                            val config = csd
                            if (config != null) annex = AnnexB.concat(config, annex)
                        }
                        TailyHost.nativePushEncoded(annex, isKey)
                    }
                }
            }
            enc.releaseOutputBuffer(index, false)
        }
    }

    private fun captureCsd(format: MediaFormat) {
        val parts = ArrayList<ByteArray>()
        for (key in listOf("csd-0", "csd-1", "csd-2")) {
            val buf = format.getByteBuffer(key) ?: continue
            val bytes = ByteArray(buf.remaining())
            buf.get(bytes)
            parts.add(AnnexB.ensureStartCodes(bytes))
        }
        if (parts.isNotEmpty()) {
            var combined = parts[0]
            for (i in 1 until parts.size) combined = AnnexB.concat(combined, parts[i])
            csd = combined
        }
    }

    private fun requestSyncFrame(enc: MediaCodec) {
        try {
            val params = Bundle()
            params.putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
            enc.setParameters(params)
        } catch (_: Throwable) {
        }
    }
}
