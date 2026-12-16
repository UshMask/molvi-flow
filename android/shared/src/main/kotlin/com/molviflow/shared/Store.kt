package com.molviflow.shared

import android.content.ContentValues
import android.content.Context
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import com.molviflow.engine.Endpoint
import com.molviflow.engine.SttMode
import java.io.File
import java.security.KeyStore
import java.security.MessageDigest
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

data class AppSettings(
    val mode: SttMode = SttMode.LOCAL_GIGAAM,
    val stt: Endpoint = Endpoint("https://api.groq.com/openai/v1", "whisper-large-v3-turbo"),
    val llm: Endpoint = Endpoint("https://openrouter.ai/api/v1", ""),
)

class SettingsStore(context: Context) {
    private val prefs = context.getSharedPreferences("settings", Context.MODE_PRIVATE)
    fun load() = AppSettings(
        runCatching { SttMode.valueOf(prefs.getString("mode", "")!!) }.getOrDefault(SttMode.LOCAL_GIGAAM),
        Endpoint(prefs.getString("stt_url", null) ?: "https://api.groq.com/openai/v1", prefs.getString("stt_model", null) ?: "whisper-large-v3-turbo"),
        Endpoint(prefs.getString("llm_url", null) ?: "https://openrouter.ai/api/v1", prefs.getString("llm_model", "")!!),
    )
    fun save(settings: AppSettings) {
        // An unused cloud provider may remain unconfigured in local mode.
        if (settings.mode == SttMode.ONLINE) settings.stt.url("audio/transcriptions")
        check(prefs.edit().putString("mode", settings.mode.name)
            .putString("stt_url", settings.stt.baseUrl.trim()).putString("stt_model", settings.stt.model.trim())
            .putString("llm_url", settings.llm.baseUrl.trim()).putString("llm_model", settings.llm.model.trim()).commit()) { "Не удалось сохранить настройки" }
    }
}

/** Keys are encrypted with Android Keystore; scoped to exact endpoint + purpose.
 * Changing a provider never forwards another provider's credential. No backup.
 */
class SecureKeys(context: Context) {
    companion object { private val keyLock = Any() }
    private val prefs = context.getSharedPreferences("provider_keys", Context.MODE_PRIVATE)
    private fun scope(endpoint: Endpoint, purpose: String): ByteArray {
        require(purpose == "stt" || purpose == "llm")
        return "$purpose|${endpoint.scope()}".toByteArray(Charsets.UTF_8)
    }
    private fun id(scope: ByteArray) = MessageDigest.getInstance("SHA-256").digest(scope).joinToString("") { "%02x".format(it) }
    private fun key(): SecretKey = synchronized(keyLock) {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey("molvi_provider_keys", null) as? SecretKey)?.let { return@synchronized it }
        KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
            init(KeyGenParameterSpec.Builder("molvi_provider_keys", KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM).setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
        }.generateKey()
    }
    fun put(endpoint: Endpoint, purpose: String, value: String) {
        val scope = scope(endpoint, purpose)
        if (value.isBlank()) { check(prefs.edit().remove(id(scope)).commit()); return }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key()); updateAAD(scope) }
        val bytes = cipher.doFinal(value.trim().toByteArray(Charsets.UTF_8))
        check(prefs.edit().putString(id(scope), Base64.encodeToString(cipher.iv + bytes, Base64.NO_WRAP)).commit())
    }
    fun get(endpoint: Endpoint, purpose: String): String {
        val scope = scope(endpoint, purpose)
        val value = prefs.getString(id(scope), null) ?: return ""
        val bytes = Base64.decode(value, Base64.NO_WRAP)
        require(bytes.size > 28) { "Ключ повреждён. Введите его заново" }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, bytes.copyOfRange(0, 12))); updateAAD(scope)
        }
        return String(cipher.doFinal(bytes.copyOfRange(12, bytes.size)), Charsets.UTF_8)
    }
}

data class Note(
    val id: String, val created: Long, val raw: String, val text: String,
    val status: String, val error: String, val polish: Boolean, val settings: AppSettings,
    val hasRecording: Boolean = false,
) {
    val canEdit: Boolean get() = raw.isNotBlank() &&
        (status == "READY" || status == "ERROR" || (status == "TRANSCRIBED" && !polish))
}

class NoteStore(private val context: Context) : SQLiteOpenHelper(context, "notes.db", null, 1) {
    override fun onCreate(db: SQLiteDatabase) {
        db.execSQL("""CREATE TABLE notes (
            id TEXT PRIMARY KEY, created INTEGER NOT NULL, raw TEXT NOT NULL DEFAULT '',
            text TEXT NOT NULL DEFAULT '', status TEXT NOT NULL, error TEXT NOT NULL DEFAULT '',
            polish INTEGER NOT NULL, mode TEXT NOT NULL, stt_url TEXT NOT NULL, stt_model TEXT NOT NULL,
            llm_url TEXT NOT NULL, llm_model TEXT NOT NULL)""")
    }
    override fun onUpgrade(db: SQLiteDatabase, oldVersion: Int, newVersion: Int) = Unit
    fun audio(id: String): File {
        require(runCatching { UUID.fromString(id).toString() == id }.getOrDefault(false))
        return File(context.filesDir, "recordings").apply { mkdirs() }.resolve("$id.wav")
    }
    fun create(settings: AppSettings, polish: Boolean, raw: String = "", forPc: Boolean = false): String {
        val id = UUID.randomUUID().toString()
        writableDatabase.insertOrThrow("notes", null, ContentValues().apply {
            put("id", id); put("created", System.currentTimeMillis()); put("raw", raw); put("text", raw)
            put("status", if (forPc) "PC_RECORDING" else if (raw.isEmpty()) "RECORDING" else "TRANSCRIBED"); put("polish", if (polish) 1 else 0)
            put("mode", settings.mode.name); put("stt_url", settings.stt.baseUrl); put("stt_model", settings.stt.model)
            put("llm_url", settings.llm.baseUrl); put("llm_model", settings.llm.model)
        })
        return id
    }
    fun update(id: String, status: String, raw: String? = null, text: String? = null, error: String = "", polish: Boolean? = null) {
        val values = ContentValues().apply {
            put("status", status); put("error", error.take(1000))
            raw?.let { put("raw", it) }; text?.let { put("text", it) }; polish?.let { put("polish", if (it) 1 else 0) }
        }
        check(writableDatabase.update("notes", values, "id=?", arrayOf(id)) == 1) { "Заметка удалена" }
    }
    fun saveEdit(id: String, previous: String, text: String): Boolean {
        val values = ContentValues().apply {
            put("status", "READY")
            put("error", "")
            put("text", text)
        }
        return writableDatabase.update("notes", values,
            "id=? AND (status IN ('READY','ERROR') OR (status='TRANSCRIBED' AND polish=0)) " +
                "AND (CASE WHEN text='' THEN raw ELSE text END)=?",
            arrayOf(id, previous)) == 1
    }
    fun list(): List<Note> = readableDatabase.query("notes", null, null, null, null, null, "created DESC").use { cursor ->
        buildList {
            while (cursor.moveToNext()) {
                fun s(name: String) = cursor.getString(cursor.getColumnIndexOrThrow(name))
                add(Note(s("id"), cursor.getLong(cursor.getColumnIndexOrThrow("created")), s("raw"), s("text"), s("status"), s("error"),
                    cursor.getInt(cursor.getColumnIndexOrThrow("polish")) != 0,
                    AppSettings(SttMode.valueOf(s("mode")), Endpoint(s("stt_url"), s("stt_model")), Endpoint(s("llm_url"), s("llm_model"))),
                    s("status") in setOf("PC_AUDIO", "ERROR") && audio(s("id")).length() >= MIN_PC_WAV))
            }
        }
    }
    fun get(id: String): Note = list().firstOrNull { it.id == id } ?: error("Заметка не найдена")
    fun delete(id: String) {
        // UUID is validated by audio() before either deletion.
        val file = audio(id)
        check(!file.exists() || file.delete()) { "Не удалось удалить аудиозапись" }
        writableDatabase.delete("notes", "id=?", arrayOf(id))
    }
}
