package com.molviflow.shared

import android.app.Application
import android.content.Intent
import android.net.Uri
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.ViewModelStoreOwner
import androidx.lifecycle.viewModelScope
import androidx.work.WorkInfo
import androidx.work.WorkManager
import com.molviflow.engine.Endpoint
import com.molviflow.engine.SttMode
import com.molviflow.engine.Wave
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.RandomAccessFile

class MolviApplication : Application(), ViewModelStoreOwner {
    // One recording/session owner across the launcher and PROCESS_TEXT activity.
    override val viewModelStore = ViewModelStore()
}

data class UiState(
    val notes: List<Note> = emptyList(),
    val corrections: Map<String, String> = emptyMap(),
    val settings: AppSettings = AppSettings(),
    val recording: Boolean = false,
    val inputLevel: Float = 0f,
    val modelInstalled: Boolean = false,
    val modelProgress: Int? = null,
    val modelError: String? = null,
    val recordingRoute: RecordingRoute? = null,
    val message: String = "",
    val exchanging: Boolean = false,
    val liveMic: Boolean = false,
    val micStopping: Boolean = false,
    val pcMessage: String = "",
    val backupName: String? = null,
)

class MolviViewModel(application: Application) : AndroidViewModel(application) {
    private val store = NoteStore(application)
    private val corrections = LocalCorrections(application)
    private val settingsStore = SettingsStore(application)
    private val keys = SecureKeys(application)
    private val models = GigaModels(application)
    private val work = WorkManager.getInstance(application)
    private val mutable = MutableStateFlow(UiState(settings = settingsStore.load(), modelInstalled = models.present()))
    val state: StateFlow<UiState> = mutable
    @Volatile private var recorder: Recording? = null
    private var pcJob: Job? = null
    private var phoneMic: PhoneMicrophone? = null
    private var pendingBackup: ByteArray? = null

    init {
        viewModelScope.launch(Dispatchers.IO) {
            // Only occurs once per application process, never during a rotation.
            store.list().filter { it.status in setOf("RECORDING", "PC_RECORDING") }.forEach { note ->
                val audio = store.audio(note.id)
                val pc = note.status == "PC_RECORDING"
                val minimum = if (pc) MIN_PC_WAV else 44 + 640
                if (audio.length() >= minimum && audio.length() <= 44 + Wave.SAMPLE_RATE * Wave.MAX_SECONDS * 2) {
                    RandomAccessFile(audio, "rw").use { file ->
                        val samples = ((file.length() - 44) / 2).toInt()
                        file.setLength(44L + samples * 2); file.seek(0); file.write(Wave.header(samples)); file.fd.sync()
                    }
                    store.update(note.id, if (pc) "PC_AUDIO" else "ERROR", error = "Запись прервана. Сохранена часть аудио")
                } else store.update(note.id, if (pc) "PC_FAILED" else "ERROR", error = "Запись прервана до получения аудио. Создайте новую")
            }
            refresh()
        }
        viewModelScope.launch {
            work.getWorkInfosByTagFlow("molvi-notes").collect { withContext(Dispatchers.IO) { refresh() } }
        }
        viewModelScope.launch {
            work.getWorkInfosForUniqueWorkFlow(ModelInstallWorker.NAME).collect { infos ->
                // An older failed job must not hide an active retry.
                val latest = infos.firstOrNull { !it.state.isFinished } ?: infos.singleOrNull()
                mutable.update { old -> old.copy(
                    modelInstalled = models.present(),
                    modelProgress = latest?.takeIf { !it.state.isFinished }?.progress?.getInt("percent", 0),
                    modelError = latest?.takeIf { it.state == WorkInfo.State.FAILED }?.outputData?.getString("error"),
                ) }
            }
        }
    }

    private fun refresh() { mutable.update { it.copy(notes = store.list(), corrections = corrections.rules(), modelInstalled = models.present()) } }
    fun message(text: String) { mutable.update { it.copy(message = text) } }
    private fun task(block: suspend () -> Unit) = viewModelScope.launch(Dispatchers.IO) {
        try { block(); refresh() }
        catch (cancelled: CancellationException) { throw cancelled }
        catch (error: Exception) { message(safeError(error)) }
    }

    internal fun saveService(area: SettingArea, mode: SttMode, endpoint: Endpoint,
                             key: String, clear: Boolean, saved: () -> Unit) = task {
        val settings = state.value.settings.withService(area, mode, endpoint)
        if (settings.mode == SttMode.ONLINE) settings.stt.url("audio/transcriptions")
        val recognition = area == SettingArea.Recognition
        if (!recognition && !clear) settings.llm.url("chat/completions")
        if ((!recognition || mode == SttMode.ONLINE) && (key.isNotBlank() || clear)) {
            keys.put(if (recognition) settings.stt else settings.llm,
                if (recognition) "stt" else "llm", if (clear) "" else key)
        }
        settingsStore.save(settings)
        mutable.update { it.copy(settings = settingsStore.load(), message = "Настройки сохранены") }
        withContext(Dispatchers.Main) { saved() }
    }

    fun selectMode(mode: SttMode) = task {
        check(!state.value.recording) { "Сначала завершите запись" }
        val settings = state.value.settings.copy(mode = mode)
        settingsStore.save(settings)
        mutable.update { it.copy(settings = settings) }
    }

    fun startRecording(watch: Boolean, polish: Boolean, forPc: Boolean = false) {
        if (recorder != null || state.value.liveMic) return
        if (forPc && (watch || polish)) return
        val snapshot = state.value.settings
        if (!forPc && snapshot.mode == SttMode.LOCAL_GIGAAM && !models.present()) {
            message("Сначала скачайте GigaAM для работы без сети")
            return
        }
        try {
            if (!forPc && snapshot.mode == SttMode.ONLINE) snapshot.stt.url("audio/transcriptions")
            if (polish) snapshot.llm.url("chat/completions")
        } catch (error: Exception) { message(safeError(error)); return }
        val recording = Recording()
        recorder = recording
        mutable.update { it.copy(recording = true, message = "",
            recordingRoute = recordingRoute(snapshot.mode, polish, forPc)) }
        viewModelScope.launch(Dispatchers.IO) {
            var id: String? = null
            try {
                id = store.create(snapshot, polish, forPc = forPc)
                recording.capture(getApplication(), store.audio(id), if (watch) 60 else Wave.MAX_SECONDS) { level ->
                    if (!watch) mutable.update { it.copy(inputLevel = level) }
                }
                if (forPc) {
                    check(store.audio(id).length() >= MIN_PC_WAV) { "Для ПК нужна запись длиной не менее 0,25 секунды" }
                    store.update(id, "PC_AUDIO")
                    message("Запись для ПК сохранена на телефоне. Откройте её для передачи")
                } else {
                    store.update(id, "PENDING")
                    ProcessingWorker.enqueue(getApplication(), id)
                }
            } catch (cancelled: CancellationException) { throw cancelled }
            catch (error: Exception) {
                id?.let { runCatching {
                    val status = if (!forPc) "ERROR" else if (store.audio(it).length() >= MIN_PC_WAV) "PC_AUDIO" else "PC_FAILED"
                    store.update(it, status, error = safeError(error))
                } }
                message(safeError(error))
            } finally {
                recorder = null
                mutable.update { it.copy(recording = false, recordingRoute = null, inputLevel = 0f) }
                refresh()
            }
        }
    }
    fun stopRecording() { recorder?.stop() }
    fun downloadModel() { ModelInstallWorker.enqueue(getApplication()) }
    fun cancelDownload() { work.cancelUniqueWork(ModelInstallWorker.NAME) }

    fun addText(raw: String, onSaved: () -> Unit) = task {
        require(raw.isNotBlank() && raw.length <= 30000) { "Текст должен содержать от 1 до 30000 символов" }
        store.create(state.value.settings, false, raw)
        withContext(Dispatchers.Main) { onSaved() }
    }
    fun improve(id: String) = task {
        val note = store.get(id)
        check(note.raw.isNotBlank()) { "Сначала распознайте запись" }
        val settings = state.value.settings
        settings.llm.url("chat/completions")
        // New version: original note and recognition snapshot are not overwritten.
        val improved = store.create(settings, true, note.raw)
        ProcessingWorker.enqueue(getApplication(), improved)
    }
    fun retry(id: String) = task {
        val note = store.get(id)
        check(note.status in setOf("ERROR", "PENDING", "TRANSCRIBED")) { "Заметка уже обрабатывается" }
        store.update(id, "PENDING")
        ProcessingWorker.enqueue(getApplication(), id)
    }
    fun delete(id: String) = task {
        val note = store.get(id)
        check(note.status !in setOf("PC_RECORDING", "RECORDING", "RECOGNIZING", "IMPROVING", "PENDING")) { "Дождитесь завершения обработки" }
        store.delete(id)
    }
    internal fun rememberCorrection(id: String, expected: String, rule: Correction) = task {
        if (store.get(id).text == expected) {
            corrections.add(rule)
            message("Замена сохранена на устройстве")
        } else message("Заметка изменилась. Замена не добавлена")
    }
    fun forgetCorrection(source: String) = task { corrections.remove(source) }

    fun saveEdited(id: String, previous: String, text: String, onSaved: () -> Unit) = task {
        require(text.isNotBlank() && text.length <= 30000)
        if (!store.saveEdit(id, previous, text)) {
            message("Заметка изменилась. Скопируйте правку и откройте заметку заново")
            return@task
        }
        refresh()
        withContext(Dispatchers.Main) { onSaved() }
    }

    fun shareIntent(note: Note) = Intent(Intent.ACTION_SEND).setType("text/plain")
        .putExtra(Intent.EXTRA_TEXT, note.text.ifBlank { note.raw })

    internal fun exchange(code: String, kind: Exchange, id: String?, source: Uri?) {
        if (state.value.exchanging || pendingBackup != null || state.value.recording) return
        mutable.update { it.copy(exchanging = true, pcMessage = "Соединение с ПК…") }
        pcJob = viewModelScope.launch {
            try {
                val reply = withContext(Dispatchers.IO) {
                    val data = when (kind) {
                        Exchange.NOTE -> store.get(requireNotNull(id)).let { it.text.ifBlank { it.raw } }.toByteArray()
                        Exchange.AUDIO -> {
                            val note = store.get(requireNotNull(id))
                            check(note.hasRecording)
                            store.audio(note.id).inputStream().use(kind::readFile)
                        }
                        Exchange.SEND_WORDS, Exchange.SEND_SCENARIO -> {
                            require(source != null && source.scheme == "content") { "Выберите файл JSON" }
                            val resolver = getApplication<Application>().contentResolver
                            checkNotNull(resolver.openInputStream(source)).use(kind::readFile)
                        }
                        else -> byteArrayOf()
                    }
                    Pairing.parse(code).exchange(kind, data)
                }
                if (kind.download) {
                    pendingBackup = reply
                    val name = if (kind == Exchange.GET_WORDS) "MolviFlow-dictionary.json" else "MolviFlow-scenario.json"
                    mutable.update { it.copy(backupName = name, pcMessage = "Файл получен. Выберите место для сохранения") }
                } else {
                    val status = reply.decodeToString().take(400).ifBlank { "ПК подтвердил приём" }
                    mutable.update { it.copy(pcMessage = status) }
                }
            } catch (e: Exception) {
                val status = when (e) {
                    is TimeoutCancellationException, is java.net.SocketTimeoutException -> "ПК не ответил вовремя. Проверьте результат на ПК"
                    is CancellationException -> "Передача прервана. Проверьте результат на ПК"
                    is PcRefusal -> "ПК отклонил запрос. " + e.message
                    is java.security.GeneralSecurityException -> "Не удалось проверить ответ ПК. Создайте новый код"
                    is org.json.JSONException -> "Нужен JSON словаря или сценария MolviFlow"
                    is IllegalArgumentException -> e.message?.take(160) ?: "Проверьте код и выбранный файл"
                    else -> "Нет подтверждения от ПК. Проверьте Wi-Fi, код приёма и выбранный файл"
                }
                mutable.update { it.copy(pcMessage = status) }
                if (e is CancellationException) throw e
            } finally {
                mutable.update { it.copy(exchanging = false) }
            }
        }
    }

    internal fun startPhoneMic(code: String) {
        if (recorder != null || pendingBackup != null || state.value.exchanging || state.value.recording) return
        val source = PhoneMicrophone()
        phoneMic = source
        mutable.update { it.copy(exchanging = true, liveMic = true, micStopping = false, pcMessage = "Проверяю подключение к ПК…") }
        pcJob = viewModelScope.launch {
            try {
                val reply = source.stream(getApplication(), Pairing.parse(code)) { progress ->
                    mutable.update { if (it.micStopping) it else it.copy(pcMessage = progress) }
                }
                mutable.update { it.copy(pcMessage = reply) }
            } catch (e: Exception) {
                val status = when (e) {
                    is TimeoutCancellationException, is java.net.SocketTimeoutException -> "Микрофон остановлен. ПК не ответил вовремя"
                    is CancellationException -> "Поток прерван. Проверьте уже распознанный текст на ПК"
                    is PcRefusal -> "ПК остановил поток. " + e.message
                    is java.security.GeneralSecurityException -> "Проверка ПК не пройдена. Создайте новый код"
                    is IllegalArgumentException -> "Проверьте код и локальный адрес вашего ПК"
                    else -> "Передача остановлена. Проверьте режим на ПК, Wi-Fi и доступ к микрофону"
                }
                mutable.update { it.copy(pcMessage = status) }
                if (e is CancellationException) throw e
            } finally {
                phoneMic = null
                mutable.update { it.copy(exchanging = false, liveMic = false, micStopping = false) }
            }
        }
    }

    internal fun stopPhoneMic() {
        val source = phoneMic ?: return
        if (state.value.micStopping) return
        source.requestStop()
        mutable.update { it.copy(micStopping = true, pcMessage = "Останавливаю микрофон и завершаю передачу…") }
        viewModelScope.launch(Dispatchers.IO) { source.releaseCapture() }
    }

    internal fun cancelExchange() {
        stopPhoneMic()
        pcJob?.cancel()
    }

    internal fun enterExchange() {
        if (!state.value.exchanging && pendingBackup == null) mutable.update { it.copy(pcMessage = "") }
    }

    internal fun discardBackup() {
        if (state.value.exchanging) return
        pendingBackup?.fill(0)
        pendingBackup = null
        mutable.update { it.copy(backupName = null, pcMessage = "") }
    }

    internal fun saveBackup(uri: Uri) {
        val data = pendingBackup ?: return
        if (state.value.exchanging || uri.scheme != "content") return
        mutable.update { it.copy(exchanging = true, pcMessage = "Сохраняю файл…") }
        viewModelScope.launch {
            try {
                withContext(Dispatchers.IO) {
                    val output = getApplication<Application>().contentResolver.openOutputStream(uri, "w")
                    checkNotNull(output).use { it.write(data) }
                }
                pendingBackup = null
                data.fill(0)
                mutable.update { it.copy(backupName = null, pcMessage = "Резервная копия сохранена") }
            } catch (e: CancellationException) { throw e }
            catch (_: Exception) { mutable.update { it.copy(pcMessage = "Не удалось записать файл. Выберите другую папку") } }
            finally { mutable.update { it.copy(exchanging = false) } }
        }
    }
}
