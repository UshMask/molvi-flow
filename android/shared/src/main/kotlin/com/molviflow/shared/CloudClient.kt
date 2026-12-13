package com.molviflow.shared

import com.molviflow.engine.Endpoint
import com.molviflow.engine.TextPolicy
import kotlinx.coroutines.suspendCancellableCoroutine
import okhttp3.Call
import okhttp3.Callback
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.MultipartBody
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.asRequestBody
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

internal suspend fun <T> Call.consumeResponse(block: (Response) -> T): T = suspendCancellableCoroutine { continuation ->
    // Remains registered through body streaming, not just until response headers.
    continuation.invokeOnCancellation { cancel() }
    enqueue(object : Callback {
        override fun onFailure(call: Call, e: IOException) { if (continuation.isActive) continuation.resumeWithException(e) }
        override fun onResponse(call: Call, response: Response) {
            try {
                val result = response.use(block)
                if (continuation.isActive) continuation.resume(result)
            } catch (error: Exception) {
                if (continuation.isActive) continuation.resumeWithException(error)
            }
        }
    })
}

class CloudClient internal constructor(
    private val credential: (Endpoint, String) -> String,
    private val client: OkHttpClient,
) {
    constructor(keys: SecureKeys) : this({ endpoint, purpose -> keys.get(endpoint, purpose) }, transport())
    companion object {
        // Never follow redirects with a credential. No HTTP logging interceptor.
        internal fun transport() = OkHttpClient.Builder().connectTimeout(20, TimeUnit.SECONDS)
            .readTimeout(120, TimeUnit.SECONDS).callTimeout(150, TimeUnit.SECONDS)
            .followRedirects(false).followSslRedirects(false).build()
    }

    private fun request(endpoint: Endpoint, purpose: String, resource: String): Request.Builder {
        val url = endpoint.url(resource)
        val key = credential(endpoint, purpose)
        return Request.Builder().url(url).apply { if (key.isNotEmpty()) header("Authorization", "Bearer $key") }
    }
    private suspend fun json(request: Request): JSONObject {
        return client.newCall(request).consumeResponse { response ->
            check(response.isSuccessful) {
                when (response.code) {
                    401, 403 -> "Сервис отклонил ключ. Проверьте настройки этого провайдера"
                    413 -> "Запись слишком длинная для сервиса. Исходная запись сохранена"
                    429 -> "Лимит запросов сервиса. Повторите позже"
                    in 300..399 -> "Сервис перенаправляет запрос. Укажите конечный HTTPS-адрес"
                    else -> "Ошибка сервиса HTTP ${response.code}. Результат сохранён для повтора"
                }
            }
            val body = response.body ?: error("Сервис вернул пустой ответ")
            // Bound even a chunked response; don't retain untrusted megabytes in RAM.
            val bytes = java.io.ByteArrayOutputStream()
            body.byteStream().use { input ->
                val buffer = ByteArray(8192)
                while (true) {
                    val count = input.read(buffer)
                    if (count < 0) break
                    check(bytes.size() + count <= 1024 * 1024) { "Ответ сервиса слишком большой" }
                    bytes.write(buffer, 0, count)
                }
            }
            JSONObject(bytes.toString("UTF-8"))
        }
    }
    suspend fun transcribe(file: File, endpoint: Endpoint): String {
        val body = MultipartBody.Builder().setType(MultipartBody.FORM)
            .addFormDataPart("model", endpoint.model.trim()).addFormDataPart("language", "ru")
            .addFormDataPart("response_format", "json")
            .addFormDataPart("file", "recording.wav", file.asRequestBody("audio/wav".toMediaType())).build()
        val result = json(request(endpoint, "stt", "audio/transcriptions").post(body).build())
        return result.optString("text").trim().also { check(it.isNotBlank()) { "Речь не распознана. Запись сохранена" } }
    }
    suspend fun polish(raw: String, endpoint: Endpoint): String {
        require(raw.isNotBlank() && raw.length <= 30000) { "Нужен текст от 1 до 30000 символов" }
        val messages = JSONArray().put(JSONObject().put("role", "system").put("content", TextPolicy.POLISH_PROMPT))
            .put(JSONObject().put("role", "user").put("content", raw))
        val body = JSONObject().put("model", endpoint.model.trim()).put("messages", messages).put("temperature", 0.2)
            .toString().toRequestBody("application/json".toMediaType())
        val result = json(request(endpoint, "llm", "chat/completions").post(body).build())
        val content = result.getJSONArray("choices").getJSONObject(0).getJSONObject("message").getString("content")
        return TextPolicy.polished(raw, content)
    }
}
