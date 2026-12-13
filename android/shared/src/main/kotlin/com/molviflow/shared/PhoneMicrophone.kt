package com.molviflow.shared

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import com.molviflow.engine.Wave
import java.io.DataInputStream
import java.io.DataOutputStream
import java.nio.ByteBuffer
import java.security.SecureRandom
import java.util.concurrent.atomic.AtomicBoolean

/** Bounded PCM transport. No microphone access until the PC acknowledges our
 * fresh challenge with the one-time key for the selected operation. */
internal class MicrophoneSession(
    private val pairing: Pairing,
    private val input: DataInputStream,
    private val output: DataOutputStream,
) {
    companion object {
        const val FRAME_BYTES = 3200 // PCM16 mono 16 kHz, 100 ms
        const val MAX_BYTES = 15 * 60 * Wave.SAMPLE_RATE * 2
        private const val START = 7
        private const val AUDIO = 8
        private const val END = 9
    }

    private val random = SecureRandom()
    private var sequence = 0
    private var active = false
    private var finished = false
    private var total = 0

    private fun send(type: Int, bytes: ByteArray) {
        pairing.writeFrame(output, type, bytes, ByteArray(12).also(random::nextBytes))
    }

    fun begin(challenge: ByteArray = ByteArray(16).also(random::nextBytes)) {
        check(!active && !finished && challenge.size == 16)
        send(START, challenge)
        val (kind, echo) = pairing.readFrame(input, 4096)
        check(kind == START && echo.contentEquals(challenge)) { "ПК не подтвердил запуск микрофона" }
        active = true
    }

    fun packet(buffer: ByteArray, count: Int): Boolean {
        require(active && !finished && count in 0..minOf(buffer.size, FRAME_BYTES) && count % 2 == 0)
        require(total + count <= MAX_BYTES)
        val payload = ByteBuffer.allocate(4 + count).putInt(sequence).put(buffer, 0, count).array()
        send(if (count == 0) END else AUDIO, payload)
        val (type, ack) = pairing.readFrame(input, 4096)
        check(ack.size == 4 && ByteBuffer.wrap(ack).int == sequence) { "Нарушена последовательность аудиопакетов" }
        check(type == END || type == AUDIO && count > 0) { "ПК не подтвердил приём звука" }
        finished = type == END
        total += count
        sequence++
        return !finished
    }

    fun stop() {
        if (!finished) packet(byteArrayOf(), 0)
    }

    fun result(): String {
        check(finished)
        val (type, status) = pairing.readFrame(input, 4096)
        check(type == 0) { "Не получено подтверждение завершения" }
        return status.decodeToString().take(400)
    }
}

/** Foreground transient source. A network failure or either stop button always
 * releases AudioRecord. Never queues a note or opens a local audio file. */
internal class PhoneMicrophone {
    private val stopping = AtomicBoolean(false)
    private val recorderLock = Any()
    private var active: AudioRecord? = null

    fun requestStop() { stopping.set(true) }

    fun releaseCapture() = synchronized(recorderLock) {
        active?.let {
            runCatching { it.stop() }
            active = null
        }
    }

    @Suppress("MissingPermission")
    private fun capture(context: Context, session: MicrophoneSession, status: (String) -> Unit) {
        if (stopping.get()) return
        check(context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            "Разрешите доступ к микрофону"
        }
        val minimum = AudioRecord.getMinBufferSize(Wave.SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
        check(minimum > 0) { "Микрофон не поддерживает PCM16 16 кГц" }
        val record = AudioRecord(MediaRecorder.AudioSource.VOICE_RECOGNITION, Wave.SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, maxOf(minimum * 2, 64_000))
        try {
            synchronized(recorderLock) {
                if (stopping.get()) return
                check(record.state == AudioRecord.STATE_INITIALIZED) { "Не удалось открыть микрофон" }
                record.startRecording()
                active = record
                check(record.recordingState == AudioRecord.RECORDSTATE_RECORDING) { "Не удалось начать запись" }
            }
            status("Микрофон включён · звук поступает на ПК")
            val buffer = ByteArray(MicrophoneSession.FRAME_BYTES)
            val bytesPerSecond = Wave.SAMPLE_RATE * 2
            var total = 0
            while (!stopping.get() && total < MicrophoneSession.MAX_BYTES) {
                val count = record.read(buffer, 0, minOf(buffer.size, MicrophoneSession.MAX_BYTES - total), AudioRecord.READ_BLOCKING)
                if (stopping.get()) break
                check(count > 0 && count % 2 == 0) { "Микрофон прервал передачу" }
                if (!session.packet(buffer, count)) break
                total += count
                if (total / bytesPerSecond != (total - count) / bytesPerSecond) {
                    val seconds = total / bytesPerSecond
                    status("Микрофон включён · %02d:%02d из 15:00".format(seconds / 60, seconds % 60))
                }
            }
        } finally {
            releaseCapture()
            record.release()
        }
    }

    suspend fun stream(context: Context, pairing: Pairing, status: (String) -> Unit): String =
        pairing.connected(17 * 60_000L) { socket ->
            socket.soTimeout = 8_000
            socket.tcpNoDelay = true
            val session = MicrophoneSession(pairing, DataInputStream(socket.getInputStream()),
                DataOutputStream(socket.getOutputStream()))
            session.begin()
            capture(context, session, status)
            status("Микрофон выключен. ПК завершает распознавание…")
            session.stop()
            socket.soTimeout = 120_000
            session.result()
        }
}
