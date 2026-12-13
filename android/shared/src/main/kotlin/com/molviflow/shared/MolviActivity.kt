package com.molviflow.shared

import android.Manifest
import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.molviflow.engine.Endpoint
import com.molviflow.engine.SttMode
import kotlinx.coroutines.delay
import java.text.DateFormat
import java.util.Date

open class MolviActivity : ComponentActivity() {
    protected open val watch: Boolean = false
    protected open val processText: Boolean = false
    private lateinit var model: MolviViewModel

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        model = ViewModelProvider(application as MolviApplication, ViewModelProvider.AndroidViewModelFactory.getInstance(application))[MolviViewModel::class.java]
        val incoming = when (intent.action) {
            Intent.ACTION_PROCESS_TEXT -> intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT)?.toString()
            Intent.ACTION_SEND -> intent.getStringExtra(Intent.EXTRA_TEXT)
            else -> null
        }.orEmpty().take(30000)
        val mayReplace = processText && !intent.getBooleanExtra(Intent.EXTRA_PROCESS_TEXT_READONLY, true)
        setContent {
            val state by model.state.collectAsStateWithLifecycle()
            DisposableEffect(state.recording, state.liveMic) {
                if (state.recording || state.liveMic) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                onDispose { window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) }
            }
            MaterialTheme(colorScheme = darkColorScheme()) {
                Surface(modifier = Modifier.fillMaxSize()) {
                    MolviScreen(model, state, watch, incoming, mayReplace) { text ->
                        setResult(Activity.RESULT_OK, Intent().putExtra(Intent.EXTRA_PROCESS_TEXT, text))
                        finish()
                    }
                }
            }
        }
    }
    override fun onStop() {
        // Capture is deliberately foreground-only in v1. Leaving the screen
        // finalizes the recording; WorkManager owns processing afterwards.
        if (::model.isInitialized) {
            model.stopRecording()
            model.stopPhoneMic()
        }
        super.onStop()
    }
}

@Composable
private fun MolviScreen(
    model: MolviViewModel, state: UiState, watch: Boolean, incoming: String,
    mayReplace: Boolean, replace: (String) -> Unit,
) {
    val context = LocalContext.current
    var page by rememberSaveable { mutableStateOf("home") }
    var selectedId by rememberSaveable { mutableStateOf<String?>(null) }
    var draft by rememberSaveable { mutableStateOf(incoming) }
    var editing by rememberSaveable(selectedId) { mutableStateOf(false) }
    var edited by rememberSaveable(selectedId) { mutableStateOf("") }
    var discardEdits by remember { mutableStateOf(false) }
    var pendingPolish by rememberSaveable { mutableStateOf(false) }
    var pendingPc by rememberSaveable { mutableStateOf(false) }
    var confirmDelete by remember { mutableStateOf<String?>(null) }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) model.startRecording(watch, pendingPolish, pendingPc)
        else model.message("Доступ к микрофону не разрешён. Его можно включить в настройках приложения")
    }
    fun record(polish: Boolean, pc: Boolean = false) {
        pendingPolish = polish
        pendingPc = pc
        if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED)
            model.startRecording(watch, polish, pc)
        else permission.launch(Manifest.permission.RECORD_AUDIO)
    }
    fun back() {
        if (editing) { discardEdits = true; return }
        if (page == "pc") model.stopPhoneMic()
        if (page != "pc") selectedId = null
        page = "home"
    }
    BackHandler(page != "home" || selectedId != null) { back() }
    val note = state.notes.firstOrNull { it.id == selectedId }
    val contentPadding = if (watch) PaddingValues(horizontal = 28.dp, vertical = 40.dp) else PaddingValues(16.dp)
    LazyColumn(
        modifier = Modifier.fillMaxSize().systemBarsPadding(),
        contentPadding = contentPadding,
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        item {
            Text(if (watch) "Молви · часы" else "Молви", style = MaterialTheme.typography.titleLarge)
            if (page != "home" || selectedId != null) TextButton(onClick = { back() }) { Text("← Назад") }
        }
        if (state.message.isNotBlank()) item {
            Text(state.message, color = MaterialTheme.colorScheme.tertiary)
            TextButton(onClick = { model.message("") }) { Text("Понятно") }
        }
        when {
            !watch && page == "pc" -> item { PcExchangePanel(model, state, note) }
            page == "settings" -> item { SettingsPanel(model, state) }
            note != null -> {
                item {
                    Text(DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT).format(Date(note.created)))
                    Text(statusLabel(note.status), color = MaterialTheme.colorScheme.primary)
                    if (note.error.isNotEmpty()) Text(note.error, color = MaterialTheme.colorScheme.error)
                }
                item {
                    if (editing) {
                        OutlinedTextField(edited, { edited = it.take(30000) }, modifier = Modifier.fillMaxWidth(), label = { Text("Текст заметки") })
                        Button(onClick = {
                            val snapshot = edited
                            model.saveEdited(note.id, snapshot) { if (edited == snapshot) editing = false }
                        }, enabled = edited.isNotBlank()) { Text("Сохранить правки") }
                    } else {
                        SelectionContainer { Text(note.text.ifBlank { note.raw }.ifBlank {
                            if (note.status.startsWith("PC_")) "Запись хранится на телефоне до удаления заметки" else "Аудиозапись ожидает обработки"
                        }) }
                        if (note.raw.isNotBlank() && note.status in setOf("READY", "ERROR", "TRANSCRIBED")) {
                            TextButton(onClick = { edited = note.text.ifBlank { note.raw }; editing = true }) { Text("Редактировать") }
                        }
                    }
                }
                if (!watch && !editing && (note.hasRecording || note.text.isNotBlank() || note.raw.isNotBlank())) item {
                    OutlinedButton(onClick = { model.enterExchange(); page = "pc" }, enabled = !state.recording, modifier = Modifier.fillMaxWidth()) {
                        Text("Передать на ПК")
                    }
                }
                if (note.raw.isNotBlank() && note.text != note.raw) item {
                    Text("Исходное распознавание", style = MaterialTheme.typography.labelLarge)
                    SelectionContainer { Text(note.raw) }
                }
                if (!editing && note.raw.isNotBlank()) {
                    item {
                        Button(onClick = { model.improve(note.id); selectedId = null }, modifier = Modifier.fillMaxWidth()) { Text("Улучшить · онлайн") }
                        Text("Создаст новую версию и отправит исходный текст выбранной LLM", style = MaterialTheme.typography.bodySmall)
                    }
                    item {
                        OutlinedButton(onClick = {
                            val clipboard = context.getSystemService(ClipboardManager::class.java)
                            clipboard.setPrimaryClip(ClipData.newPlainText("Молви", note.text.ifBlank { note.raw }))
                            model.message("Текст скопирован")
                        }, modifier = Modifier.fillMaxWidth()) { Text("Скопировать") }
                        if (!watch) OutlinedButton(onClick = {
                            context.startActivity(Intent.createChooser(model.shareIntent(note), "Отправить текст"))
                        }, modifier = Modifier.fillMaxWidth()) { Text("Поделиться") }
                        if (mayReplace) Button(onClick = { replace(note.text.ifBlank { note.raw }) }, modifier = Modifier.fillMaxWidth()) { Text("Заменить выделение") }
                    }
                }
                if (!editing && note.status in setOf("ERROR", "PENDING", "TRANSCRIBED")) item {
                    OutlinedButton(onClick = { model.retry(note.id) }, modifier = Modifier.fillMaxWidth()) { Text("Повторить обработку") }
                }
                if (!editing && note.status in setOf("READY", "ERROR", "TRANSCRIBED", "PC_AUDIO", "PC_FAILED")) item {
                    TextButton(onClick = { confirmDelete = note.id }, enabled = !state.exchanging) { Text("Удалить заметку") }
                }
            }
            else -> {
                item {
                    Text(if (state.settings.mode == SttMode.LOCAL_GIGAAM) "STT: на устройстве · GigaAM" else "STT: онлайн · русский")
                    TextButton(onClick = { page = "settings" }, enabled = !state.recording) { Text("Настройки") }
                    if (!watch) TextButton(onClick = { model.enterExchange(); page = "pc" }, enabled = !state.recording) {
                        Text(if (state.backupName == null) "Обмен с ПК" else "Сохранить файл с ПК")
                    }
                }
                item {
                    if (state.recording) {
                        var seconds by remember { mutableIntStateOf(0) }
                        LaunchedEffect(Unit) { while (true) { delay(1000); seconds++ } }
                        Button(onClick = model::stopRecording, modifier = Modifier.fillMaxWidth()) { Text("■ Стоп · ${seconds} с") }
                        Text("При уходе с экрана запись завершится и сохранится", style = MaterialTheme.typography.bodySmall)
                    } else {
                        Button(onClick = { record(false) }, modifier = Modifier.fillMaxWidth()) { Text("● Диктовать") }
                        OutlinedButton(onClick = { record(true) }, modifier = Modifier.fillMaxWidth()) { Text("Диктовать + улучшить") }
                        Text(if (state.settings.mode == SttMode.ONLINE) "Аудио отправится STT-сервису. Улучшение отправляет текст LLM."
                            else "Распознавание без сети. При улучшении текст отправится LLM.", style = MaterialTheme.typography.bodySmall)
                        if (!watch) {
                            OutlinedButton(onClick = { record(false, true) }, enabled = !state.exchanging, modifier = Modifier.fillMaxWidth()) {
                                Text("Запись для ПК")
                            }
                            Text("До 2 минут. Без облака и обработки на телефоне. Аудио хранится до удаления заметки.", style = MaterialTheme.typography.bodySmall)
                        }
                    }
                }
                if (!watch || draft.isNotBlank()) item {
                    OutlinedTextField(draft, { draft = it.take(30000) }, modifier = Modifier.fillMaxWidth(), label = { Text("Текст или новая заметка") })
                    Button(onClick = {
                        val snapshot = draft
                        model.addText(snapshot) { if (draft == snapshot) draft = "" }
                    }, enabled = draft.isNotBlank() && !state.recording) { Text("Сохранить текст") }
                }
                item { Text("Заметки · ${state.notes.size}", style = MaterialTheme.typography.titleMedium) }
                if (state.notes.isEmpty()) item { Text("Здесь появятся ваши записи. История хранится только на этом устройстве.") }
                items(state.notes, key = { it.id }) { entry ->
                    OutlinedButton(onClick = { selectedId = entry.id }, modifier = Modifier.fillMaxWidth()) {
                        Column(Modifier.fillMaxWidth()) {
                            Text(entry.text.ifBlank { entry.raw }.ifBlank { "Голосовая заметка" }.take(90), maxLines = 3)
                            Text(statusLabel(entry.status), style = MaterialTheme.typography.labelSmall)
                        }
                    }
                }
            }
        }
        item { Spacer(Modifier.height(if (watch) 20.dp else 8.dp)) }
    }
    if (discardEdits) AlertDialog(onDismissRequest = { discardEdits = false },
        title = { Text("Отменить несохранённые правки?") },
        confirmButton = { TextButton(onClick = { discardEdits = false; editing = false }) { Text("Отменить правки") } },
        dismissButton = { TextButton(onClick = { discardEdits = false }) { Text("Продолжить редактирование") } })
    confirmDelete?.let { id ->
        AlertDialog(onDismissRequest = { confirmDelete = null }, title = { Text("Удалить запись?") },
            text = { Text("Текст и оставшееся аудио будут удалены с этого устройства.") },
            confirmButton = { TextButton(onClick = { model.delete(id); confirmDelete = null; selectedId = null }) { Text("Удалить") } },
            dismissButton = { TextButton(onClick = { confirmDelete = null }) { Text("Отмена") } })
    }
}

@Composable
private fun SettingsPanel(model: MolviViewModel, state: UiState) {
    var mode by rememberSaveable { mutableStateOf(state.settings.mode) }
    var sttUrl by rememberSaveable { mutableStateOf(state.settings.stt.baseUrl) }
    var sttModel by rememberSaveable { mutableStateOf(state.settings.stt.model) }
    var llmUrl by rememberSaveable { mutableStateOf(state.settings.llm.baseUrl) }
    var llmModel by rememberSaveable { mutableStateOf(state.settings.llm.model) }
    // Secrets are deliberately NOT rememberSaveable: never enter saved-state bundles.
    var sttKey by remember { mutableStateOf("") }
    var llmKey by remember { mutableStateOf("") }
    var clearStt by remember { mutableStateOf(false) }
    var clearLlm by remember { mutableStateOf(false) }
    var confirmDownload by remember { mutableStateOf(false) }
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("Распознавание", style = MaterialTheme.typography.titleMedium)
        FilterChip(selected = mode == SttMode.LOCAL_GIGAAM, onClick = { mode = SttMode.LOCAL_GIGAAM }, label = { Text("На устройстве · GigaAM") })
        FilterChip(selected = mode == SttMode.ONLINE, onClick = { mode = SttMode.ONLINE }, label = { Text("Онлайн") })
        Text("Язык: русский. Автоматического перехода в облако нет.")
        Text(if (state.modelInstalled) "Файлы GigaAM установлены; SHA-256 проверяется перед распознаванием" else "GigaAM не установлена · 215 МиБ")
        state.modelProgress?.let { percent ->
            LinearProgressIndicator(progress = { percent / 100f }, modifier = Modifier.fillMaxWidth())
            Text("Установка модели: $percent%")
            TextButton(onClick = model::cancelDownload) { Text("Отменить загрузку") }
        } ?: OutlinedButton(onClick = { confirmDownload = true }) { Text("Скачать / проверить GigaAM") }
        Text("На Watch 7 скорость, память и батарея требуют проверки на устройстве. Модель не загружается автоматически.", style = MaterialTheme.typography.bodySmall)
        HorizontalDivider()
        Text("Онлайн STT · OpenAI-совместимый API")
        OutlinedTextField(sttUrl, { sttUrl = it; sttKey = ""; clearStt = false }, label = { Text("Базовый HTTPS URL STT") }, modifier = Modifier.fillMaxWidth())
        OutlinedTextField(sttModel, { sttModel = it }, label = { Text("Модель STT") }, modifier = Modifier.fillMaxWidth())
        OutlinedTextField(sttKey, { sttKey = it }, label = { Text("Новый ключ STT") }, visualTransformation = PasswordVisualTransformation(), modifier = Modifier.fillMaxWidth())
        Row { Checkbox(clearStt, { clearStt = it }); Text("Удалить ключ STT") }
        HorizontalDivider()
        Text("Улучшение текста · онлайн LLM")
        OutlinedTextField(llmUrl, { llmUrl = it; llmKey = ""; clearLlm = false }, label = { Text("Базовый HTTPS URL LLM") }, modifier = Modifier.fillMaxWidth())
        OutlinedTextField(llmModel, { llmModel = it }, label = { Text("Модель LLM") }, modifier = Modifier.fillMaxWidth())
        OutlinedTextField(llmKey, { llmKey = it }, label = { Text("Новый ключ LLM") }, visualTransformation = PasswordVisualTransformation(), modifier = Modifier.fillMaxWidth())
        Row { Checkbox(clearLlm, { clearLlm = it }); Text("Удалить ключ LLM") }
        Text("Пустое поле сохраняет ранее введённый ключ для этого адреса. При смене адреса старый ключ не передаётся новому сервису.", style = MaterialTheme.typography.bodySmall)
        Button(onClick = {
            model.saveSettings(AppSettings(mode, Endpoint(sttUrl, sttModel), Endpoint(llmUrl, llmModel)), sttKey, llmKey, clearStt, clearLlm)
            sttKey = ""; llmKey = ""
        }, modifier = Modifier.fillMaxWidth()) { Text("Сохранить настройки") }
        Text("Заметки не синхронизируются. Аудио хранится временно до успешной обработки; при ошибке — до повтора или удаления заметки.", style = MaterialTheme.typography.bodySmall)
    }
    if (confirmDownload) AlertDialog(onDismissRequest = { confirmDownload = false },
        title = { Text("Скачать GigaAM?") }, text = { Text("Будет загружено около 215 МиБ с GitHub по сети. Файлы проверяются по SHA-256. Желательно Wi-Fi и зарядка.") },
        confirmButton = { TextButton(onClick = { confirmDownload = false; model.downloadModel() }) { Text("Скачать") } },
        dismissButton = { TextButton(onClick = { confirmDownload = false }) { Text("Отмена") } })
}

private fun statusLabel(status: String) = when (status) {
    "PC_RECORDING" -> "Запись для ПК"
    "PC_AUDIO" -> "Аудио для ПК"
    "PC_FAILED" -> "Запись для ПК прервана"
    "RECORDING" -> "Запись"
    "PENDING" -> "В очереди"
    "RECOGNIZING" -> "Распознавание"
    "TRANSCRIBED" -> "Текст сохранён"
    "IMPROVING" -> "Улучшение LLM"
    "READY" -> "Сохранено"
    "ERROR" -> "Нужно внимание"
    else -> status
}
