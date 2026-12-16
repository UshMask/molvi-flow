package com.molviflow.shared

import android.content.Context
import androidx.work.CoroutineWorker
import androidx.work.Data
import androidx.work.ExistingWorkPolicy
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import com.molviflow.engine.SttMode
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

class ProcessingWorker(context: Context, parameters: WorkerParameters) : CoroutineWorker(context, parameters) {
    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        val id = inputData.getString("note") ?: return@withContext Result.failure()
        NoteStore(applicationContext).use { store ->
            try {
                val note = store.get(id)
                // PC-only recordings must never enter mobile ASR, even after a worker retry.
                if (note.status.startsWith("PC_")) return@withContext Result.failure()
                val cloud = CloudClient(SecureKeys(applicationContext))
                var raw = note.raw
                if (raw.isBlank()) {
                    store.update(id, "RECOGNIZING")
                    raw = when (note.settings.mode) {
                        SttMode.LOCAL_GIGAAM -> GigaRecognizer(GigaModels(applicationContext)).transcribe(store.audio(id))
                        SttMode.ONLINE -> cloud.transcribe(store.audio(id), note.settings.stt)
                    }
                    // Commit recognition before any LLM/network operation; retries keep this text.
                    val corrected = applyCorrections(raw, LocalCorrections(applicationContext).rules())
                    store.update(id, "TRANSCRIBED", raw = raw, text = corrected)
                }
                if (note.polish) {
                    store.update(id, "IMPROVING")
                    val text = cloud.polish(raw, note.settings.llm)
                    // Always polish the raw input. The personal dictionary stays on the device.
                    val corrected = applyCorrections(text, LocalCorrections(applicationContext).rules())
                    store.update(id, "READY", text = corrected)
                } else store.update(id, "READY")
                // Successful transcript is durable; audio is only retained for failed/pending work.
                val audio = store.audio(id)
                if (audio.exists()) audio.delete()
                Result.success()
            } catch (cancelled: CancellationException) {
                // WorkManager may reschedule after OS interruption. Do not turn cancellation into success.
                runCatching { store.update(id, "PENDING", error = "Обработка прервана. Можно повторить") }
                throw cancelled
            } catch (error: Exception) {
                // Do not echo provider response bodies, credentials or request URLs.
                val message = safeError(error)
                runCatching { store.update(id, "ERROR", error = message) }
                Result.failure()
            }
        }
    }
    companion object {
        fun enqueue(context: Context, id: String) {
            val request = OneTimeWorkRequestBuilder<ProcessingWorker>()
                .setInputData(Data.Builder().putString("note", id).build()).addTag("note:$id").addTag("molvi-notes").build()
            WorkManager.getInstance(context).enqueueUniqueWork("note:$id", ExistingWorkPolicy.KEEP, request)
        }
    }
}

class ModelInstallWorker(context: Context, parameters: WorkerParameters) : CoroutineWorker(context, parameters) {
    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        try {
            var previous = -1
            GigaModels(applicationContext).install { percent ->
                if (percent != previous) {
                    previous = percent
                    setProgressAsync(Data.Builder().putInt("percent", percent).build())
                }
            }
            Result.success()
        } catch (cancelled: CancellationException) { throw cancelled }
        catch (error: Exception) { Result.failure(Data.Builder().putString("error", installError(error)).build()) }
    }
    companion object {
        const val NAME = "gigaam-install"
        fun enqueue(context: Context) {
            WorkManager.getInstance(context).enqueueUniqueWork(NAME, ExistingWorkPolicy.KEEP,
                OneTimeWorkRequestBuilder<ModelInstallWorker>().addTag(NAME).build())
        }
    }
}

internal fun installError(error: Exception): String = when (error) {
    is java.net.UnknownHostException, is java.net.SocketTimeoutException ->
        "Не удалось подключиться к серверу. Проверьте интернет и повторите загрузку."
    is java.io.IOException -> "Проверьте интернет и свободное место на устройстве."
    else -> "Не удалось установить модель. Повторите загрузку."
}

internal fun safeError(error: Exception): String = when (error) {
    is java.net.UnknownHostException -> "Нет соединения с сервисом. Запись сохранена; повторите позже"
    is java.net.SocketTimeoutException -> "Сервис не ответил вовремя. Запись сохранена"
    is javax.net.ssl.SSLException -> "Не удалось установить защищённое соединение"
    is java.io.IOException -> "Ошибка сети или файла. Проверьте соединение и свободное место"
    is org.json.JSONException -> "Неожиданный формат ответа сервиса"
    is IllegalArgumentException, is IllegalStateException -> error.message?.takeIf {
        !it.contains(Regex("https?://|Bearer |sk-", RegexOption.IGNORE_CASE))
    }?.take(500) ?: "Проверьте настройки и повторите обработку"
    else -> "Не удалось обработать запись (${error.javaClass.simpleName}). Исходные данные сохранены"
}
