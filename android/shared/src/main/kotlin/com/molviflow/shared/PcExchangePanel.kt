package com.molviflow.shared

import android.Manifest
import android.content.pm.PackageManager
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp

@Composable
internal fun PcExchangePanel(model: MolviViewModel, state: UiState, note: Note?) {
    val choices = buildList {
        if (note == null) addAll(Exchange.entries.filter { it.download || it.upload })
        else {
            if (note.text.isNotBlank() || note.raw.isNotBlank()) add(Exchange.NOTE)
            if (note.hasRecording) add(Exchange.AUDIO)
        }
    }
    var kind by remember(choices) { mutableStateOf(choices.firstOrNull()) }
    // Never persist the pairing code in saved instance state.
    var code by remember { mutableStateOf("") }
    var microphone by remember(note?.id) { mutableStateOf(note == null) }
    val context = LocalContext.current
    fun startMic() {
        if (code.isBlank() || !microphone || note != null) return
        model.startPhoneMic(code)
        code = ""
    }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) startMic() else model.message("Для передачи звука нужен доступ к микрофону")
    }
    var source by remember { mutableStateOf<Uri?>(null) }
    val choose = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { source = it }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/json")) {
        if (it != null) model.saveBackup(it)
    }
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text("Связь с ПК", style = MaterialTheme.typography.titleLarge)
        if (state.pcMessage.isNotBlank()) Text(state.pcMessage, color = MaterialTheme.colorScheme.tertiary)
        if (state.exchanging) {
            LinearProgressIndicator(modifier = Modifier.fillMaxWidth())
            if (state.liveMic && !state.micStopping) {
                Button(onClick = model::stopPhoneMic, modifier = Modifier.fillMaxWidth()) { Text("Остановить микрофон") }
            } else if (state.backupName == null) TextButton(onClick = model::cancelExchange) { Text("Прервать") }
            return@Column
        }
        if (state.backupName != null) {
            Text("Выберите локальную папку для личных данных. Провайдер облачного хранилища может синхронизировать выбранный файл.")
            Button(onClick = { save.launch(state.backupName) }, modifier = Modifier.fillMaxWidth()) { Text("Сохранить JSON…") }
            TextButton(onClick = model::discardBackup) { Text("Удалить копию из памяти") }
            return@Column
        }
        val selected = kind ?: return@Column
        if (note == null) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                FilterChip(selected = microphone, onClick = { microphone = true; source = null },
                    label = { Text("Микрофон") })
                FilterChip(selected = !microphone, onClick = { microphone = false },
                    label = { Text("Файлы") })
            }
            if (microphone) {
                Text("Телефон как микрофон", style = MaterialTheme.typography.titleMedium)
                Text("Звук передаётся до 15 минут. Компьютер распознаёт речь локально. При выходе с экрана микрофон выключится.")
            } else {
                Text("Словари и сценарии", style = MaterialTheme.typography.titleMedium)
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    for (send in listOf(true, false)) {
                        FilterChip(selected = selected.upload == send, onClick = {
                            if (selected.upload != send) {
                                source = null
                                kind = choices.first { it.upload == send }
                            }
                        }, label = { Text(if (send) "На ПК" else "С ПК") })
                    }
                }
            }
        }
        if (!microphone) {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                choices.filter { note != null || it.upload == selected.upload }.forEach { option ->
                    FilterChip(selected = selected == option, onClick = {
                        if (selected != option) { source = null; kind = option }
                    }, label = { Text(when (option) {
                        Exchange.NOTE -> "Текст"
                        Exchange.AUDIO -> "Запись"
                        Exchange.SEND_WORDS, Exchange.GET_WORDS -> "Словарь"
                        else -> "Сценарий"
                    }) })
                }
            }
        }
        val desktop = if (microphone) "Микрофон" else when (selected) {
            Exchange.NOTE -> "Заметки → Текст"
            Exchange.AUDIO -> "Заметки → Запись"
            Exchange.SEND_WORDS -> "Файлы → С телефона → Словарь"
            Exchange.SEND_SCENARIO -> "Файлы → С телефона → Сценарий"
            Exchange.GET_WORDS -> "Файлы → На телефон → Словарь"
            else -> "Файлы → На телефон → Сценарий"
        }
        HorizontalDivider()
        Text("На компьютере", style = MaterialTheme.typography.titleMedium)
        Text("Откройте «Инструменты → Телефон → $desktop» и нажмите «Показать код».")
        Text("Нужна общая домашняя сеть. Код действует пять минут для одного подключения.", style = MaterialTheme.typography.bodyMedium)
        if (selected == Exchange.NOTE && note != null) {
            Text("Будет отправлен сохранённый текст", style = MaterialTheme.typography.labelLarge)
            Text(note.text.ifBlank { note.raw }.take(200), maxLines = 4)
        }
        if (selected == Exchange.AUDIO) Text("Аудиозапись поступит на ПК для локального распознавания. Файл останется на телефоне до удаления заметки.")
        if (!microphone && selected.upload) {
            OutlinedButton(onClick = { choose.launch(arrayOf("application/json", "text/plain", "application/octet-stream")) }) {
                Text(if (source == null) "Выбрать JSON…" else "Файл выбран · заменить")
            }
        }
        OutlinedTextField(code, { code = it.take(100) }, singleLine = true,
            label = { Text("Код с компьютера") },
            placeholder = { Text("192.168.1.2:порт/ключ") },
            visualTransformation = PasswordVisualTransformation(),
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password),
            modifier = Modifier.fillMaxWidth())
        if (microphone) Button(onClick = {
            if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED)
                startMic()
            else permission.launch(Manifest.permission.RECORD_AUDIO)
        }, enabled = code.isNotBlank() && !state.recording, modifier = Modifier.fillMaxWidth()) {
            Text("Включить микрофон для ПК")
        } else Button(onClick = {
            model.exchange(code, selected, note?.id, source)
            code = ""
        }, enabled = code.isNotBlank() && (!selected.upload || source != null) && !state.recording,
            modifier = Modifier.fillMaxWidth()) { Text(selected.title) }
        if (note == null && !microphone) Text("Для отправки текста или записи откройте заметку → «Передать на ПК».", style = MaterialTheme.typography.bodySmall)
    }
}
