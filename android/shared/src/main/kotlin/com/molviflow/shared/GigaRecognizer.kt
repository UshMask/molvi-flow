package com.molviflow.shared

import android.content.Context
import ai.onnxruntime.OnnxJavaType
import ai.onnxruntime.OnnxTensor
import ai.onnxruntime.OrtEnvironment
import ai.onnxruntime.OrtSession
import ai.onnxruntime.TensorInfo
import com.molviflow.engine.Ctc
import com.molviflow.engine.GigaFrontend
import com.molviflow.engine.GigaModel
import com.molviflow.engine.Wave
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import okhttp3.OkHttpClient
import okhttp3.Request
import java.io.File
import java.nio.FloatBuffer
import java.nio.LongBuffer
import java.security.MessageDigest
import java.util.concurrent.TimeUnit

class GigaModels(context: Context) {
    val directory = File(context.filesDir, "models").apply { mkdirs() }
    fun file(asset: GigaModel.Asset) = File(directory, asset.name)
    fun present() = GigaModel.assets.all { file(it).length() == it.bytes }
    suspend fun verify() {
        for (asset in GigaModel.assets) {
            currentCoroutineContext().ensureActive()
            check(file(asset).length() == asset.bytes) { "Модель GigaAM не установлена. Скачайте её в настройках (215 МиБ)" }
            check(hash(file(asset)) == asset.sha256) { "Файлы GigaAM повреждены. Повторите установку" }
        }
    }
    suspend fun install(progress: (Int) -> Unit) {
        val client = OkHttpClient.Builder().connectTimeout(20, TimeUnit.SECONDS)
            .readTimeout(60, TimeUnit.SECONDS).callTimeout(20, TimeUnit.MINUTES)
            .followSslRedirects(false).build()
        val total = GigaModel.assets.sumOf { it.bytes }
        val context = currentCoroutineContext()
        var finished = 0L
        for (asset in GigaModel.assets) {
            if (file(asset).length() == asset.bytes && hash(file(asset)) == asset.sha256) { finished += asset.bytes; continue }
            val partial = File(directory, asset.name + ".part")
            try {
                partial.outputStream().use { output ->
                    val request = Request.Builder().url("${GigaModel.BASE}/${asset.name}").build()
                    client.newCall(request).consumeResponse { response ->
                        context.ensureActive()
                        check(response.isSuccessful) { "Не удалось скачать модель: HTTP ${response.code}" }
                        val body = response.body ?: error("Пустая загрузка модели")
                        body.byteStream().use { input ->
                            val buffer = ByteArray(64 * 1024)
                            var received = 0L
                            while (true) {
                                context.ensureActive()
                                val count = input.read(buffer)
                                if (count < 0) break
                                received += count
                                check(received <= asset.bytes) { "Размер загружаемой модели не соответствует манифесту" }
                                output.write(buffer, 0, count)
                                progress(((finished + received) * 100 / total).toInt())
                            }
                            output.fd.sync()
                        }
                    }
                }
                check(partial.length() == asset.bytes && hash(partial) == asset.sha256) { "Проверка SHA-256 модели не пройдена" }
                check(partial.renameTo(file(asset))) { "Не удалось установить проверенную модель" }
                finished += asset.bytes
            } finally {
                // Fixed file in private models directory, never a user-supplied path.
                if (partial.exists()) partial.delete()
            }
        }
        progress(100)
    }
    private suspend fun hash(file: File): String {
        val hash = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { input ->
            val buffer = ByteArray(128 * 1024)
            while (true) {
                currentCoroutineContext().ensureActive()
                val count = input.read(buffer)
                if (count < 0) break
                hash.update(buffer, 0, count)
            }
        }
        return hash.digest().joinToString("") { "%02x".format(it) }
    }
}

class GigaRecognizer(private val models: GigaModels) {
    companion object { private val inference = kotlinx.coroutines.sync.Mutex() }
    suspend fun transcribe(wav: File): String {
        inference.lock()
        try { return transcribeExclusive(wav) } finally { inference.unlock() }
    }
    private suspend fun transcribeExclusive(wav: File): String {
        models.verify()
        val samples = Wave.decode(wav.readBytes())
        require(samples.size >= 320) { "Запись слишком короткая" }
        val context = currentCoroutineContext()
        val environment = OrtEnvironment.getEnvironment()
        val vocab = Ctc.vocabulary(models.file(GigaModel.vocab).readText())
        OrtSession.SessionOptions().use { options ->
            options.setIntraOpNumThreads(2); options.setInterOpNumThreads(1)
            options.setOptimizationLevel(OrtSession.SessionOptions.OptLevel.BASIC_OPT)
            options.setMemoryPatternOptimization(false)
            environment.createSession(models.file(GigaModel.model).absolutePath, options).use { session ->
                val featureName = session.inputInfo.entries.single { (_, node) ->
                    (node.info as? TensorInfo)?.let { it.type == OnnxJavaType.FLOAT && it.shape.size == 3 } == true
                }.key
                val lengthName = session.inputInfo.entries.single { (_, node) ->
                    (node.info as? TensorInfo)?.let { it.type == OnnxJavaType.INT64 && it.shape.size == 1 } == true
                }.key
                var text = ""
                var offset = 0
                // Short windows reduce peak activation memory on a 2GB watch.
                val window = 10 * Wave.SAMPLE_RATE
                val step = 8 * Wave.SAMPLE_RATE
                while (offset < samples.size) {
                    context.ensureActive()
                    val end = minOf(offset + window, samples.size)
                    if (end - offset < 320) break
                    val features = GigaFrontend.compute(samples.copyOfRange(offset, end)) { context.ensureActive() }
                    OnnxTensor.createTensor(environment, FloatBuffer.wrap(features.values), longArrayOf(1, 64, features.frames.toLong())).use { input ->
                        OnnxTensor.createTensor(environment, LongBuffer.wrap(longArrayOf(features.frames.toLong())), longArrayOf(1)).use { lengths ->
                            session.run(mapOf(featureName to input, lengthName to lengths)).use { result ->
                                context.ensureActive()
                                val tensor = result[0] as OnnxTensor
                                val info = tensor.info
                                check(info.shape.size == 3 && info.shape[0] == 1L && info.shape[2] == 257L) { "Неожиданный выход GigaAM" }
                                val buffer = tensor.floatBuffer
                                val logits = FloatArray(buffer.remaining()); buffer.get(logits)
                                text = Ctc.stitch(text, Ctc.decode(logits, info.shape[1].toInt(), info.shape[2].toInt(), vocab))
                            }
                        }
                    }
                    if (end == samples.size) break
                    offset += step
                }
                return text.also { check(it.isNotBlank()) { "Речь не распознана. Аудиозапись сохранена" } }
            }
        }
    }
}
