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
    var microphone by remember { mutableStateOf(false) }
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
        Text("Обмен с ПК", style = MaterialTheme.typography.titleLarge)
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
        Text("В одной домашней сети выберите на ПК то же действие и включите приём. Код действует пять минут для одной передачи.")
        if (note == null) {
            FilterChip(selected = microphone, onClick = { microphone = true; source = null },
                label = { Text("Телефон как микрофон") })
            if (microphone) Text("Прямой звук до 15 минут. Распознавание на ПК без облака и сохранения аудио. При выходе с экрана микрофон выключится.")
            else Text("Словари и сценарии передаются как резервные файлы JSON. Для передачи заметки откройте её в списке.", style = MaterialTheme.typography.bodySmall)
        }
        choices.forEach { option ->
            FilterChip(selected = !microphone && kind == option, onClick = {
                microphone = false
                if (kind != option) { source = null; kind = option }
            }, label = { Text(option.title) })
        }
        val selected = kind ?: return@Column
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
            label = { Text("Одноразовый код с ПК") },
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
    }
}
