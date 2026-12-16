package com.molviflow.shared

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.provider.Settings
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import com.molviflow.engine.Endpoint
import com.molviflow.engine.SttMode

internal enum class SettingArea(val title: String) {
    Recognition("Распознавание"), Dictionary("Словарь на телефоне"),
    Polish("Улучшение текста"), Privacy("Данные и доступ")
}

// Each form edits one service. A hidden online draft must not change the stored endpoint.
internal fun AppSettings.withService(area: SettingArea, selected: SttMode, endpoint: Endpoint) = when (area) {
    SettingArea.Recognition -> copy(mode = selected, stt = if (selected == SttMode.ONLINE) endpoint else stt)
    SettingArea.Polish -> copy(llm = endpoint)
    else -> error("Выберите сервис")
}

@Composable
internal fun SettingsPanel(model: MolviViewModel, state: UiState, watch: Boolean, section: SettingArea?,
                           open: (SettingArea) -> Unit, dirty: (Boolean) -> Unit) {
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Text(section?.title ?: "Настройки", style = if (watch) MaterialTheme.typography.titleMedium else MaterialTheme.typography.headlineSmall)
        when (section) {
            null -> SettingArea.entries.filterNot { watch && it == SettingArea.Dictionary }.forEach { area ->
                val summary = when (area) {
                    SettingArea.Recognition -> when {
                        state.settings.mode == SttMode.ONLINE -> "Онлайн · " + state.settings.stt.model
                        state.modelProgress != null -> "Загрузка модели · " + state.modelProgress + "%"
                        state.modelInstalled -> "На устройстве · GigaAM"
                        else -> "Скачать GigaAM для работы без сети"
                    }
                    SettingArea.Dictionary -> "Сохранённые замены · " + state.corrections.size
                    SettingArea.Polish -> state.settings.llm.model.ifBlank { "Подключить онлайн-сервис" }
                    SettingArea.Privacy -> "Микрофон, заметки и аудио"
                }
                ListItem(
                    headlineContent = { Text(area.title) },
                    supportingContent = { Text(summary) },
                    trailingContent = { Text("›", style = MaterialTheme.typography.titleLarge) },
                    modifier = Modifier.clickable { open(area) },
                )
            }
            SettingArea.Dictionary -> {
                Text("Исправьте слово в заметке и выберите «Запомнить». Замена будет действовать на этом телефоне.")
                if (state.corrections.isEmpty()) Text("Пока нет сохранённых замен", color = MaterialTheme.colorScheme.onSurfaceVariant)
                else LazyColumn(Modifier.heightIn(max = 360.dp)) {
                    items(state.corrections.keys.sorted(), key = { it }) { source ->
                        HorizontalDivider()
                        Text(source + " → " + state.corrections[source])
                        TextButton(onClick = { model.forgetCorrection(source) }) { Text("Удалить замену") }
                    }
                }
            }
            SettingArea.Privacy -> {
                val context = LocalContext.current
                fun hasMicAccess() = context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
                var granted by remember { mutableStateOf(hasMicAccess()) }
                LifecycleEventEffect(Lifecycle.Event.ON_RESUME) { granted = hasMicAccess() }
                Text("Микрофон", style = MaterialTheme.typography.titleMedium)
                Text(if (granted) "Доступ разрешён" else "Для записи разрешите доступ к микрофону.")
                OutlinedButton(onClick = {
                    val intent = Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                        Uri.fromParts("package", context.packageName, null))
                    try {
                        context.startActivity(intent)
                    } catch (_: android.content.ActivityNotFoundException) {
                        model.message("Откройте разрешения Молви в настройках устройства")
                    }
                }) { Text("Разрешения приложения") }
                HorizontalDivider()
                Text("Заметки и аудио", style = MaterialTheme.typography.titleMedium)
                Text("После успешной обработки остаётся текст. При ошибке запись хранится до повтора или удаления заметки.")
                if (!watch) Text("Запись для ПК остаётся на телефоне до удаления заметки. Замены в словаре удаляются отдельно.")
            }
            else -> ServiceEditor(model, state, section, dirty)
        }
    }
}

@Composable
private fun ServiceEditor(model: MolviViewModel, state: UiState, area: SettingArea, dirty: (Boolean) -> Unit) {
    val speech = area == SettingArea.Recognition
    val current = if (speech) state.settings.stt else state.settings.llm
    var mode by rememberSaveable { mutableStateOf(state.settings.mode) }
    var url by rememberSaveable { mutableStateOf(current.baseUrl) }
    var name by rememberSaveable { mutableStateOf(current.model) }
    // Never include credentials in a saved instance state or reuse them across addresses.
    var secret by remember { mutableStateOf("") }
    var clear by remember { mutableStateOf(false) }
    val endpoint = Endpoint(url.trim(), name.trim())
    val online = !speech || mode == SttMode.ONLINE
    val changed = state.settings.withService(area, mode, endpoint) != state.settings ||
        (online && (secret.isNotBlank() || clear))
    SideEffect { dirty(changed) }
    if (speech) {
        Column {
            FilterChip(selected = !online, onClick = {
                mode = SttMode.LOCAL_GIGAAM
                secret = ""
                clear = false
            }, label = { Text("На устройстве · GigaAM") })
            FilterChip(selected = online, onClick = { mode = SttMode.ONLINE }, label = { Text("Онлайн") })
        }
        if (!online || state.modelProgress != null) {
            Text(if (state.modelInstalled) "Русский язык · модель установлена" else "Для диктовки без интернета скачайте GigaAM.")
            ModelInstallControls(state, false, model::downloadModel, model::cancelDownload)
        }
    }
    if (online) {
        Text(if (speech) "Сервис получит аудио для распознавания." else "Сервис получит исходный текст, когда вы выберете улучшение онлайн.")
        OutlinedTextField(url, { url = it; secret = ""; clear = false }, singleLine = true,
            label = { Text("Адрес сервиса (HTTPS)") }, modifier = Modifier.fillMaxWidth())
        OutlinedTextField(name, { name = it }, singleLine = true, label = { Text("Модель") }, modifier = Modifier.fillMaxWidth())
        OutlinedTextField(secret, { secret = it }, singleLine = true, enabled = !clear,
            label = { Text("Новый ключ") }, visualTransformation = PasswordVisualTransformation(), modifier = Modifier.fillMaxWidth())
        Text("Оставьте поле пустым, чтобы сохранить ключ для этого адреса.", style = MaterialTheme.typography.bodySmall)
        Row(verticalAlignment = Alignment.CenterVertically) {
            Checkbox(clear, { clear = it; secret = "" })
            Text("Удалить ключ для этого адреса")
        }
    }
    if (changed) Button(onClick = {
        val submittedKey = secret
        val submittedClear = clear
        model.saveService(area, mode, endpoint, secret, clear) {
            if (secret == submittedKey && clear == submittedClear) {
                secret = ""
                clear = false
            }
        }
    }, modifier = Modifier.fillMaxWidth()) { Text("Сохранить") }
}
