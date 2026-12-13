package com.molviflow.shared

import com.molviflow.engine.Wave
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.InputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.Socket
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

internal const val MIN_PC_WAV = 44 + Wave.SAMPLE_RATE / 4 * 2

internal enum class Exchange(val code: Int, val title: String, val maxBytes: Int) {
    NOTE(1, "Отправить текст", 256 * 1024),
    AUDIO(2, "Отправить запись", 44 + Wave.SAMPLE_RATE * 2 * Wave.MAX_SECONDS),
    SEND_WORDS(3, "Отправить словарь", 2_000_000),
    SEND_SCENARIO(4, "Отправить сценарий", 65_536),
    GET_WORDS(5, "Получить словарь", 2_000_000),
    GET_SCENARIO(6, "Получить сценарий", 65_536);

    val download get() = this == GET_WORDS || this == GET_SCENARIO
    val upload get() = this == SEND_WORDS || this == SEND_SCENARIO

    fun validate(data: ByteArray) {
        require(data.size in 1..maxBytes) { "Размер файла не подходит для выбранного действия" }
        when (this) {
            NOTE -> require(data.decodeToString(throwOnInvalidSequence = true).isNotBlank())
            AUDIO -> require(
                data.size >= MIN_PC_WAV && data.size % 2 == 0 &&
                    data.copyOfRange(0, 44).contentEquals(Wave.header((data.size - 44) / 2))
            ) { "Для ПК нужна целая запись от 0,25 до 120 секунд" }
            SEND_WORDS, GET_WORDS -> {
                val words = JSONArray(data.decodeToString(throwOnInvalidSequence = true))
                require(words.length() <= 5000) { "Допускается до 5000 слов" }
                repeat(words.length()) { i ->
                    val entry = words.getJSONObject(i)
                    require(entry.has("source") && entry.has("replacement") &&
                        entry.keys().asSequence().all { it in dictionaryFields }) { "Ожидается словарь MolviFlow" }
                }
            }
            SEND_SCENARIO, GET_SCENARIO -> {
                val scenario = JSONObject(data.decodeToString(throwOnInvalidSequence = true))
                require(scenario.getInt("version") == 1 && scenario.has("id") && scenario.has("stages") &&
                    scenario.keys().asSequence().all { it in scenarioFields }) {
                    "Ожидается сценарий MolviFlow"
                }
            }
        }
    }

    fun readFile(input: InputStream): ByteArray {
        val out = ByteArrayOutputStream()
        val chunk = ByteArray(8192)
        while (true) {
            val size = input.read(chunk)
            if (size == -1) break
            require(size > 0 && out.size() + size <= maxBytes) { "Слишком большой или нечитаемый файл" }
            out.write(chunk, 0, size)
        }
        return out.toByteArray()
    }

    private companion object {
        val dictionaryFields = setOf("id", "kind", "source", "replacement", "language", "application", "enabled")
        val scenarioFields = setOf("id", "name", "version", "local_only", "stages")
    }
}

// One connection per code. Neither the code nor the raw key enters a Bundle, logs or preferences.
internal class Pairing private constructor(val address: InetSocketAddress, private val secret: ByteArray) {
    companion object {
        private const val OVERHEAD = 29 // 12-byte nonce, one type byte and 16-byte GCM tag
        private val pattern = Regex("""([0-9]{1,3}(?:\.[0-9]{1,3}){3}):([0-9]{1,5})/([0-9a-fA-F]{32})""")

        fun parse(input: String): Pairing {
            val match = pattern.matchEntire(input.filterNot(Char::isWhitespace))
                ?: throw IllegalArgumentException("Введите полный код с экрана ПК")
            val (host, portText, key) = match.destructured
            val port = portText.toInt()
            val parts = host.split('.').map { it.toInt() }
            require(port in 1..65535 && parts.all { it in 0..255 } && (
                parts[0] == 10 || (parts[0] == 172 && parts[1] in 16..31) ||
                    (parts[0] == 192 && parts[1] == 168)
            )) { "Нужны частный IPv4-адрес и порт домашней сети" }
            val address = InetAddress.getByAddress(ByteArray(4) { parts[it].toByte() })
            return Pairing(InetSocketAddress(address, port), ByteArray(16) {
                key.substring(it * 2, it * 2 + 2).toInt(16).toByte()
            })
        }
    }

    private fun cipher(mode: Int, nonce: ByteArray, direction: String): Cipher {
        require(nonce.size == 12)
        return Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(mode, SecretKeySpec(secret, "AES"), GCMParameterSpec(128, nonce))
            updateAAD(("molviflow/1/" + direction).toByteArray())
        }
    }

    internal fun writeRequest(out: DataOutputStream, transfer: Exchange, data: ByteArray, nonce: ByteArray) {
        require(data.size <= transfer.maxBytes && (!transfer.download || data.isEmpty()))
        writeFrame(out, transfer.code, data, nonce)
    }

    internal fun writeFrame(out: DataOutputStream, type: Int, data: ByteArray, nonce: ByteArray) {
        val cipher = cipher(Cipher.ENCRYPT_MODE, nonce, "request")
        val encrypted = cipher.doFinal(byteArrayOf(type.toByte()) + data)
        out.writeInt(data.size + OVERHEAD)
        out.write(nonce)
        out.write(encrypted)
        out.flush()
    }

    internal fun readFrame(input: DataInputStream, limit: Int): Pair<Int, ByteArray> {
        val length = input.readInt()
        require(length in OVERHEAD..limit + OVERHEAD) { "Некорректный размер ответа ПК" }
        val nonce = ByteArray(12).also(input::readFully)
        val encrypted = ByteArray(length - nonce.size).also(input::readFully)
        val decoded = cipher(Cipher.DECRYPT_MODE, nonce, "response").doFinal(encrypted)
        val code = decoded.first().toInt() and 255
        val body = decoded.copyOfRange(1, decoded.size)
        if (code == 255) throw PcRefusal(body.decodeToString().take(400))
        return code to body
    }

    internal fun readReply(input: DataInputStream, transfer: Exchange): ByteArray {
        val limit = if (transfer.download) transfer.maxBytes else 256 * 1024
        val (code, body) = readFrame(input, limit)
        val expected = when (transfer) {
            Exchange.GET_WORDS -> 3
            Exchange.GET_SCENARIO -> 4
            else -> 0
        }
        require(code == expected) { "ПК ответил на другое действие" }
        if (transfer.download) transfer.validate(body)
        return body
    }

    suspend fun exchange(transfer: Exchange, data: ByteArray): ByteArray = withContext(Dispatchers.IO) {
        // A malformed selection must not consume the one-time pairing on the PC.
        if (transfer.download) require(data.isEmpty()) else transfer.validate(data)
        connected(130_000) { socket ->
            socket.soTimeout = 120_000
            val nonce = ByteArray(12).also(SecureRandom()::nextBytes)
            writeRequest(DataOutputStream(socket.getOutputStream()), transfer, data, nonce)
            readReply(DataInputStream(socket.getInputStream()), transfer)
        }
    }

    internal suspend fun <T> connected(timeoutMs: Long, block: (Socket) -> T): T = withContext(Dispatchers.IO) {
        try {
            // Closing the socket interrupts both blocking writes and reads on cancellation.
            withTimeout(timeoutMs) {
                suspendCancellableCoroutine { result ->
                    Socket(Proxy.NO_PROXY).use { socket ->
                        result.invokeOnCancellation { runCatching { socket.close() } }
                        try {
                            socket.connect(address, 8_000)
                            result.resume(block(socket))
                        } catch (e: Exception) {
                            result.resumeWithException(e)
                        }
                    }
                }
            }
        } finally {
            secret.fill(0)
        }
    }
}

internal class PcRefusal(message: String) : Exception(message)
