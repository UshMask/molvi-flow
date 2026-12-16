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
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.collectAsStateWithLifecycle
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
            MaterialTheme(colorScheme = if (watch) darkColorScheme() else phoneColors) {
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
    var editing by rememberSaveable { mutableStateOf(false) }
    var edited by rememberSaveable { mutableStateOf("") }
    var previousText by rememberSaveable { mutableStateOf("") }
    var suggested by remember(selectedId) { mutableStateOf<Correction?>(null) }
    var showOriginal by rememberSaveable(selectedId) { mutableStateOf(false) }
    fun beginEdit(entry: Note) {
        selectedId = entry.id
        previousText = entry.text.ifBlank { entry.raw }
        edited = previousText
        editing = true
    }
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
    var targetPage by remember { mutableStateOf<String?>(null) }
    var settingsDirty by remember { mutableStateOf(false) }
    var section by rememberSaveable { mutableStateOf<SettingArea?>(null) }
    var editorSession by rememberSaveable { mutableIntStateOf(0) }
    fun openSection(area: SettingArea) {
        // Never restore a discarded settings draft when reopening the same list item.
        editorSession++
        section = area
    }
    var modePrompt by remember { mutableStateOf<String?>(null) }
    var composing by rememberSaveable { mutableStateOf(incoming.isNotBlank()) }
    fun navigate(target: String) {
        if (state.recording) return
        if (editing && edited != previousText) { discardEdits = true; return }
        editing = false
        if ((page == "pc" && state.exchanging) || (page == "settings" && settingsDirty)) {
            targetPage = target
            return
        }
        if (page != "pc" && target != "pc") selectedId = null
        section = null
        if (target == "pc") model.enterExchange()
        page = target
    }
    fun goBack() = navigate(if (page == "settings" && section != null) "settings" else "home")
    BackHandler((page != "home" || selectedId != null) && !state.recording) { goBack() }
    targetPage?.let { destination ->
        if (page == "settings") AlertDialog(onDismissRequest = { targetPage = null },
            title = { Text("Выйти без сохранения настроек?") },
            confirmButton = { TextButton(onClick = {
                settingsDirty = false
                targetPage = null
                navigate(destination)
            }) { Text("Не сохранять") } },
            dismissButton = { TextButton(onClick = { targetPage = null }) { Text("Остаться") } })
        else AlertDialog(onDismissRequest = { targetPage = null },
            title = { Text("Завершить связь с ПК?") },
            text = { Text(if (state.liveMic) "Микрофон будет выключен." else "Передача будет остановлена.") },
            confirmButton = { TextButton(onClick = {
                if (state.liveMic) model.stopPhoneMic() else if (state.exchanging) model.cancelExchange()
                targetPage = null
                page = destination
            }) { Text("Остановить и выйти") } },
            dismissButton = { TextButton(onClick = { targetPage = null }) { Text("Остаться") } })
    }
    modePrompt?.let { action ->
        val pc = action == "pc"
        AlertDialog(onDismissRequest = { modePrompt = null },
            title = { Text(if (pc) "Запись для ПК" else "Диктовать и улучшить онлайн") },
            text = { Text(if (pc) "До двух минут. Без обработки на телефоне. Аудио хранится до удаления заметки."
                else "Текст получит сервис улучшения." + if (state.settings.mode == SttMode.ONLINE) " Аудио получит сервис распознавания." else "") },
            confirmButton = { TextButton(onClick = { modePrompt = null; record(!pc, pc) }) { Text("Записать") } },
            dismissButton = { TextButton(onClick = { modePrompt = null }) { Text("Отмена") } })
    }
    val note = state.notes.firstOrNull { it.id == selectedId }
    val contentPadding = if (watch) PaddingValues(horizontal = 28.dp, vertical = 40.dp) else PaddingValues(16.dp)
    val historyScroll = androidx.compose.foundation.lazy.rememberLazyListState()
    val detailScroll = androidx.compose.foundation.lazy.rememberLazyListState()
    val history = !watch && page == "home" && note == null
    val newest = state.notes.firstOrNull()?.created
    var lastCreated by rememberSaveable { mutableStateOf(newest) }
    LaunchedEffect(page, section, selectedId, state.recording, newest, composing, if (watch) state.message else null) {
        if (!history) detailScroll.scrollToItem(0)
        else if (state.recording || composing || (newest ?: 0L) > (lastCreated ?: Long.MAX_VALUE))
            historyScroll.scrollToItem(0)
        lastCreated = newest
    }
    suggested?.let { rule ->
        if (note != null && note.text == edited) {
            val existing = state.corrections[rule.from.lowercase()]
            AlertDialog(onDismissRequest = { suggested = null },
                title = { Text(if (existing == null) "Запомнить замену?" else "Изменить замену?") },
                text = {
                    Text("«" + rule.from + "» → «" + rule.to + "»" +
                        (existing?.let { "\nСейчас в словаре — «$it»." } ?: "") +
                        "\nПрименять к новым диктовкам на этом устройстве. Словарь хранится отдельно от заметок.")
                },
                confirmButton = { TextButton(onClick = {
                    model.rememberCorrection(note.id, edited, rule)
                    suggested = null
                }) { Text("Запомнить") } },
                dismissButton = { TextButton(onClick = { suggested = null }) { Text("Пропустить") } })
        }
    }
    Column(Modifier.fillMaxSize().systemBarsPadding().imePadding()) {
        LazyColumn(
            state = if (history) historyScroll else detailScroll,
            modifier = Modifier.fillMaxWidth().weight(1f),
            contentPadding = contentPadding,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            item {
                if (watch) Text("Молви · часы", style = MaterialTheme.typography.titleLarge)
                else PhoneBrand {
                    if (page == "home" && note == null) RecordingOptions(
                        enabled = !state.recording && !state.exchanging, add = { composing = true },
                        polish = { modePrompt = "polish" }, forPc = { modePrompt = "pc" })
                }
                if (section != null || selectedId != null || (watch && page != "home")) {
                    TextButton(onClick = { goBack() }) { Text(if (section == null) "Назад" else "‹ Настройки") }
                }
            }
            if (watch && state.message.isNotBlank()) item {
                Text(state.message, color = MaterialTheme.colorScheme.tertiary)
                TextButton(onClick = { model.message("") }) { Text("Понятно") }
            }
            when {
                !watch && page == "pc" -> item { PcExchangePanel(model, state, note) }
                page == "settings" -> item(key = "settings-$editorSession-$section") {
                    SettingsPanel(model, state, watch, section, ::openSection, { settingsDirty = it })
                }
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
                                val before = previousText
                                model.saveEdited(note.id, before, snapshot) {
                                    if (selectedId == note.id && editing && previousText == before) {
                                        previousText = snapshot
                                        if (edited == snapshot) {
                                            editing = false
                                            if (!watch) suggested = suggestCorrection(before, snapshot)?.takeUnless {
                                                state.corrections[it.from.lowercase()] == it.to
                                            }
                                        }
                                    }
                                }
                            }, enabled = edited.isNotBlank() && edited != previousText) { Text("Сохранить правку") }
                            TextButton(onClick = { if (edited == previousText) editing = false else discardEdits = true }) { Text("Отмена") }
                        } else {
                            SelectionContainer { Text(note.text.ifBlank { note.raw }.ifBlank {
                                if (note.status.startsWith("PC_")) "Запись хранится на телефоне до удаления заметки" else "Аудиозапись ожидает обработки"
                            }) }
                            if (note.canEdit) {
                                TextButton(onClick = { beginEdit(note) }) { Text("Исправить") }
                            }
                        }
                    }
                    if (!editing && note.raw.isNotBlank()) {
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
                    if (!watch && !editing && (note.hasRecording || note.text.isNotBlank() || note.raw.isNotBlank())) item {
                        OutlinedButton(onClick = { model.enterExchange(); page = "pc" }, enabled = !state.recording, modifier = Modifier.fillMaxWidth()) {
                            Text("Передать на ПК")
                        }
                    }
                    if (note.raw.isNotBlank() && (if (editing) edited else note.text) != note.raw) item {
                        TextButton(onClick = { showOriginal = !showOriginal }) {
                            Text(if (showOriginal) "Скрыть исходник" else "Показать исходник")
                        }
                        if (showOriginal) SelectionContainer { Text(note.raw) }
                    }
                    if (!editing && note.raw.isNotBlank()) item {
                        Button(onClick = { model.improve(note.id); selectedId = null }, modifier = Modifier.fillMaxWidth()) {
                            Text("Улучшить исходник онлайн")
                        }
                        Text("Сервис получит исходный текст без правок. Результат появится в новой заметке.", style = MaterialTheme.typography.bodySmall)
                    }
                    if (!editing && note.status in setOf("ERROR", "PENDING", "TRANSCRIBED")) item {
                        OutlinedButton(onClick = { model.retry(note.id) }, modifier = Modifier.fillMaxWidth()) { Text("Повторить обработку") }
                    }
                    if (!editing && note.status in setOf("READY", "ERROR", "TRANSCRIBED", "PC_AUDIO", "PC_FAILED")) item {
                        TextButton(onClick = { confirmDelete = note.id }, enabled = !state.exchanging) { Text("Удалить заметку") }
                    }
                }
                !watch -> {
                    if (composing && !state.recording) item {
                        OutlinedTextField(draft, { draft = it.take(30000) }, modifier = Modifier.fillMaxWidth(), label = { Text("Текст заметки") })
                        Row {
                            Button(onClick = {
                                val snapshot = draft
                                model.addText(snapshot) { if (draft == snapshot) { draft = ""; composing = false } }
                            }, enabled = draft.isNotBlank()) { Text("Сохранить") }
                            TextButton(onClick = { composing = false }) { Text("Свернуть") }
                        }
                    }
                    item {
                        PhoneRecorder(state, start = { record(false) }, stop = model::stopRecording,
                            settings = { navigate("settings"); openSection(SettingArea.Recognition) },
                            download = model::downloadModel, cancel = model::cancelDownload)
                    }
                    if (state.backupName != null) item {
                        TextButton(onClick = { navigate("pc") }) { Text("Сохранить файл с ПК") }
                    }
                    if (!state.recording) items(state.notes, key = { it.id }) { entry ->
                        PhoneNote(entry, entry.id == state.notes.first().id,
                            open = { selectedId = entry.id },
                            copy = {
                                context.getSystemService(ClipboardManager::class.java)
                                    .setPrimaryClip(ClipData.newPlainText("Молви", entry.text.ifBlank { entry.raw }))
                                model.message("Текст скопирован")
                            },
                            edit = { beginEdit(entry) },
                            share = { context.startActivity(Intent.createChooser(model.shareIntent(entry), "Отправить текст")) })
                    }
                }
                else -> {
                    item {
                        Text(if (state.settings.mode == SttMode.LOCAL_GIGAAM) "STT: на устройстве · GigaAM" else "STT: онлайн · русский")
                        TextButton(onClick = { page = "settings" }, enabled = !state.recording) { Text("Настройки") }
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
                        }
                    }
                    if (draft.isNotBlank()) item {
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
        if (!watch && state.message.isNotBlank()) {
            Snackbar(action = { TextButton(onClick = { model.message("") }) { Text("Понятно") } }) {
                Text(state.message)
            }
        }
        if (!watch && note == null) PhoneNavigation(page, !state.recording) { navigate(it) }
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

internal fun statusLabel(status: String) = when (status) {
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
