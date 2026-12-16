package com.molviflow.shared

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import com.molviflow.engine.Wave
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File
import java.io.RandomAccessFile
import java.util.concurrent.atomic.AtomicBoolean

class Recording {
    private val stopping = AtomicBoolean(false)
    fun stop() { stopping.set(true) }

    @Suppress("MissingPermission")
    suspend fun capture(context: Context, file: File, maxSeconds: Int, onLevel: (Float) -> Unit = {}): Int = withContext(Dispatchers.IO) {
        check(context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) { "Разрешите доступ к микрофону" }
        require(maxSeconds in 1..Wave.MAX_SECONDS)
        val minimum = AudioRecord.getMinBufferSize(Wave.SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
        check(minimum > 0) { "Микрофон не поддерживает PCM16 16 кГц" }
        val record = AudioRecord(MediaRecorder.AudioSource.VOICE_RECOGNITION, Wave.SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, maxOf(minimum * 2, 6400))
        try {
            check(record.state == AudioRecord.STATE_INITIALIZED) { "Не удалось открыть микрофон" }
            RandomAccessFile(file, "rw").use { output ->
                output.setLength(0); output.write(Wave.header(0)); output.fd.sync()
                var samples = 0
                val buffer = ByteArray(3200)
                record.startRecording()
                check(record.recordingState == AudioRecord.RECORDSTATE_RECORDING) { "Не удалось начать запись" }
                while (!stopping.get() && samples < maxSeconds * Wave.SAMPLE_RATE) {
                    val wanted = minOf(buffer.size, (maxSeconds * Wave.SAMPLE_RATE - samples) * 2)
                    val count = record.read(buffer, 0, wanted, AudioRecord.READ_BLOCKING)
                    check(count > 0 && count % 2 == 0) { "Микрофон прервал запись ($count). Часть записи сохранена" }
                    onLevel(pcmLevel(buffer, count))
                    output.seek(44L + samples * 2); output.write(buffer, 0, count)
                    samples += count / 2
                    output.seek(0); output.write(Wave.header(samples))
                    if (samples % Wave.SAMPLE_RATE < buffer.size / 2) output.fd.sync()
                }
                output.fd.sync()
                check(samples >= 320) { "Запись слишком короткая" }
                samples
            }
        } finally {
            runCatching { if (record.recordingState == AudioRecord.RECORDSTATE_RECORDING) record.stop() }
            record.release()
        }
    }
}

// Signed PCM16 little endian. Do not include stale bytes from a short final read.
internal fun pcmLevel(bytes: ByteArray, count: Int): Float {
    var peak = 0
    for (i in 0 until count step 2) {
        val sample = (bytes[i].toInt() and 255) or (bytes[i + 1].toInt() shl 8)
        peak = maxOf(peak, kotlin.math.abs(sample))
    }
    return kotlin.math.sqrt(peak / 32768f)
}
