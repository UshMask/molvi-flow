package com.molviflow.shared

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.molviflow.engine.SttMode
import kotlinx.coroutines.delay
import java.text.DateFormat
import java.util.Date

private val Mint = Color(0xFF73E5B1)
private val Graphite = Color(0xFF14181C)
private val Muted = Color(0xFFB7C1CA)
private val Active = Color(0xFF253B34)
internal val phoneColors = darkColorScheme(
    primary = Mint, onPrimary = Graphite, primaryContainer = Active, onPrimaryContainer = Mint,
    secondaryContainer = Active, onSecondaryContainer = Mint, tertiary = Mint,
    background = Graphite, surface = Graphite, surfaceContainer = Graphite,
    onBackground = Color(0xFFF0F3F5), onSurface = Color(0xFFF0F3F5),
    onSurfaceVariant = Muted, outlineVariant = Color(0xFF363E46),
)

@Composable
internal fun PhoneNavigation(page: String, enabled: Boolean, navigate: (String) -> Unit) {
    NavigationBar(containerColor = Graphite, windowInsets = WindowInsets(0)) {
        listOf(
            Triple("home", "Заметки", R.drawable.tabler_notebook),
            Triple("pc", "Связь с ПК", R.drawable.tabler_device_desktop),
            Triple("settings", "Настройки", R.drawable.tabler_settings),
        ).forEach { (key, title, icon) ->
            NavigationBarItem(selected = page == key, enabled = enabled,
                onClick = { if (page != key) navigate(key) },
                icon = { Icon(painterResource(icon), null) }, label = { Text(title) },
                colors = NavigationBarItemDefaults.colors(selectedTextColor = Mint, selectedIconColor = Mint))
        }
    }
}

@Composable
internal fun PhoneBrand(actions: @Composable RowScope.() -> Unit = {}) {
    Row(Modifier.fillMaxWidth().heightIn(min = 48.dp), verticalAlignment = Alignment.CenterVertically) {
        Image(painterResource(R.drawable.molvi_flow), null, Modifier.size(36.dp))
        Spacer(Modifier.width(6.dp))
        Text("Molvi Flow", fontWeight = FontWeight.Bold, fontSize = 21.sp)
        Spacer(Modifier.weight(1f))
        actions()
    }
}

@Composable
internal fun RecordingOptions(enabled: Boolean, add: () -> Unit, polish: () -> Unit, forPc: () -> Unit) {
    var menu by remember { mutableStateOf(false) }
    Box {
        IconButton(onClick = { menu = true }, enabled = enabled) {
            Icon(painterResource(R.drawable.tabler_dots), "Другие способы ввода")
        }
        DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
            DropdownMenuItem(text = { Text("Написать заметку") }, onClick = { menu = false; add() })
            DropdownMenuItem(text = { Text("Диктовать и улучшить онлайн") }, onClick = { menu = false; polish() })
            DropdownMenuItem(text = { Text("Запись для ПК") }, onClick = { menu = false; forPc() })
        }
    }
}

@Composable
private fun Meter(modifier: Modifier, reverse: Boolean, recording: Boolean, level: Float) {
    val bars = remember { floatArrayOf(.12f,.25f,.42f,.18f,.37f,.62f,.34f,.15f,.46f,1f,.72f,.24f,.5f,.85f,.48f,.16f) }
    val color = if (recording) MaterialTheme.colorScheme.error else Mint
    Canvas(modifier.height(54.dp)) {
        val step = size.width / bars.size
        val scale = if (recording) .1f + level * .9f else .85f
        bars.forEachIndexed { index, gain ->
            val x = ((if (reverse) bars.lastIndex - index else index) + .5f) * step
            val h = gain * scale * size.height / 2
            drawLine(color.copy(alpha = .28f + .72f * gain),
                Offset(x, center.y - h), Offset(x, center.y + h), minOf(step * .55f, 3.dp.toPx()), StrokeCap.Round)
        }
    }
}

enum class RecordingRoute(val label: String) {
    LOCAL("На телефоне"), ONLINE("Онлайн"), FOR_PC("Запись для ПК"),
    LOCAL_POLISH("Текст онлайн"), ONLINE_POLISH("Звук и текст онлайн")
}

internal fun recordingRoute(mode: SttMode, polish: Boolean, forPc: Boolean) = when {
    forPc -> RecordingRoute.FOR_PC
    mode == SttMode.ONLINE -> if (polish) RecordingRoute.ONLINE_POLISH else RecordingRoute.ONLINE
    polish -> RecordingRoute.LOCAL_POLISH
    else -> RecordingRoute.LOCAL
}

internal fun UiState.needsModel() =
    settings.mode == SttMode.LOCAL_GIGAAM && !modelInstalled && !recording

@Composable
internal fun ModelInstallControls(state: UiState, home: Boolean, download: () -> Unit, cancel: () -> Unit) {
    var confirm by rememberSaveable { mutableStateOf(false) }
    val percent = state.modelProgress
    if (percent != null) {
        Text(if (percent >= 100) "Проверяем файлы…" else "Загрузка модели · $percent%")
        LinearProgressIndicator(progress = { percent / 100f }, modifier = Modifier.fillMaxWidth())
        TextButton(onClick = cancel) { Text("Отменить загрузку") }
    } else {
        state.modelError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        val label = when {
            state.modelError != null -> "Повторить загрузку"
            state.modelInstalled -> "Проверить модель"
            else -> "Скачать модель · 215 МиБ"
        }
        if (home) Button(onClick = { confirm = true }, modifier = Modifier.fillMaxWidth()) { Text(label) }
        else OutlinedButton(onClick = { confirm = true }) { Text(label) }
    }
    if (confirm && percent == null) AlertDialog(
        onDismissRequest = { confirm = false },
        title = { Text(if (state.modelInstalled) "Проверить GigaAM?" else "Скачать GigaAM?") },
        text = { Text("Для установки может потребоваться до 215 МиБ с GitHub. Лучше использовать Wi-Fi. Микрофон включится только при записи.") },
        confirmButton = { TextButton(onClick = { confirm = false; download() }) {
            Text(if (state.modelInstalled) "Проверить" else "Скачать")
        } },
        dismissButton = { TextButton(onClick = { confirm = false }) { Text("Отмена") } }
    )
}

@Composable
internal fun PhoneRecorder(
    state: UiState, start: () -> Unit, stop: () -> Unit, settings: () -> Unit,
    download: () -> Unit, cancel: () -> Unit,
) {
    val route = state.recordingRoute ?: recordingRoute(state.settings.mode, false, false)
    val missing = state.needsModel()
    var seconds by remember(state.recording) { mutableIntStateOf(0) }
    if (state.recording) LaunchedEffect(Unit) { while (true) { delay(1000); seconds++ } }
    val label = when {
        state.recording -> "Остановить · $seconds с"
        else -> "Записать"
    }
    Column(horizontalAlignment = Alignment.CenterHorizontally, modifier = Modifier.fillMaxWidth()) {
        Row(Modifier.fillMaxWidth().padding(top = 14.dp), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text("Заметки", Modifier.weight(1f), fontSize = 26.sp, fontWeight = FontWeight.Bold)
            if (!missing) {
                val onDevice = route == RecordingRoute.LOCAL || route == RecordingRoute.FOR_PC
                Box(Modifier.size(8.dp).background(if (onDevice) Mint else Color(0xFFFFBF78), CircleShape))
                Text(route.label, fontSize = 14.sp)
            }
        }
        if (missing) {
            Spacer(Modifier.height(22.dp))
            Card(colors = CardDefaults.cardColors(containerColor = Color(0xFF20272D))) {
                Column(Modifier.fillMaxWidth().padding(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("Диктовка без интернета", style = MaterialTheme.typography.titleLarge)
                    Text("GigaAM распознаёт русскую речь на телефоне. Для диктовки достаточно скачать модель один раз.",
                        color = Muted)
                    ModelInstallControls(state, true, download, cancel)
                    if (state.modelProgress == null) TextButton(onClick = settings) { Text("Выбрать другой способ") }
                }
            }
            Spacer(Modifier.height(16.dp))
            HorizontalDivider()
            return@Column
        }
        Spacer(Modifier.height(32.dp))
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(16.dp)) {
            Meter(Modifier.weight(1f), false, state.recording, state.inputLevel)
            FilledIconButton(
                onClick = if (state.recording) stop else start,
                enabled = state.recording || !state.liveMic,
                modifier = Modifier.size(96.dp), shape = CircleShape,
                colors = IconButtonDefaults.filledIconButtonColors(
                    containerColor = if (state.recording) MaterialTheme.colorScheme.error else Mint,
                    contentColor = Graphite),
            ) {
                Icon(painterResource(if (state.recording) R.drawable.tabler_player_stop else R.drawable.tabler_microphone),
                    label, Modifier.size(52.dp))
            }
            Meter(Modifier.weight(1f), true, state.recording, state.inputLevel)
        }
        Spacer(Modifier.height(14.dp))
        Text(label, fontWeight = FontWeight.Bold, fontSize = 21.sp)
        val hint = when {
            route == RecordingRoute.FOR_PC -> "Запись хранится на телефоне до удаления. Передайте её на ПК вручную."
            route == RecordingRoute.LOCAL_POLISH -> "Звук останется на телефоне. Текст получит сервис улучшения"
            state.recording -> "При выходе запись завершится"
            route == RecordingRoute.ONLINE -> "Аудио получит выбранный сервис"
            state.notes.isEmpty() -> "Нажмите на микрофон и произнесите фразу"
            else -> null
        }
        if (hint != null) Text(hint, color = Muted, style = MaterialTheme.typography.bodyMedium)
        Spacer(Modifier.height(32.dp))
        HorizontalDivider()
    }
}

@Composable
internal fun PhoneNote(note: Note, latest: Boolean, open: () -> Unit, copy: () -> Unit, edit: () -> Unit, share: () -> Unit) {
    val text = note.text.ifBlank { note.raw }
    val date = if (android.text.format.DateUtils.isToday(note.created)) DateFormat.getTimeInstance(DateFormat.SHORT)
        else DateFormat.getDateTimeInstance(DateFormat.SHORT, DateFormat.SHORT)
    Column(Modifier.fillMaxWidth().clickable(onClickLabel = "Открыть заметку", onClick = open).padding(vertical = 10.dp)) {
        Text(date.format(Date(note.created)) + if (note.status == "READY") "" else " · " + statusLabel(note.status),
            color = if (note.error.isEmpty()) Muted else MaterialTheme.colorScheme.error, fontSize = 14.sp)
        Spacer(Modifier.height(8.dp))
        Text(text.ifBlank { if (note.hasRecording) "Открыть запись" else statusLabel(note.status) },
            fontSize = if (latest) 19.sp else 16.sp, lineHeight = if (latest) 27.sp else 23.sp,
            maxLines = if (latest) 6 else 2, overflow = TextOverflow.Ellipsis)
    }
    if (latest && text.isNotBlank()) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
            TextButton(onClick = copy, modifier = Modifier.weight(1f), contentPadding = PaddingValues(2.dp)) {
                Icon(painterResource(R.drawable.tabler_copy), null, Modifier.size(18.dp))
                Spacer(Modifier.width(5.dp))
                Text("Копировать", fontSize = 13.sp)
            }
            if (note.canEdit) {
                TextButton(onClick = edit, modifier = Modifier.weight(1f), contentPadding = PaddingValues(2.dp)) {
                    Icon(painterResource(R.drawable.tabler_pencil), null, Modifier.size(18.dp))
                    Spacer(Modifier.width(5.dp))
                    Text("Исправить", fontSize = 13.sp)
                }
            }
            IconButton(onClick = share) { Icon(painterResource(R.drawable.tabler_share), "Поделиться", Modifier.size(21.dp)) }
        }
    }
}
