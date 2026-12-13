# Wake word: модели openWakeWord + Silero VAD — установка, контракт I/O, проверка

> Статус: **проверено на живых моделях** 2026-11-07.
> Окружение проверки: Windows 11, Python 3.11.9, `onnx 1.23.2`, `onnxruntime 1.31.1` (CPUExecutionProvider).
> Все цифры ниже получены реальным прогоном моделей, а не переписаны из документации.
>
> Связанный код: `crates/molvi-core/src/wakeword.rs` (KWS-каскад), `crates/molvi-core/src/vad.rs` (VAD).
> Модели — данные, а не код: в репозиторий они не коммитятся.

---

## 1. Установленные файлы

В Windows модели находятся в `%APPDATA%\Molviflow\models`.

| Файл | URL (openWakeWord v0.5.1) | Размер, байт | SHA-256 | Назначение |
|---|---|---|---|---|
| `melspectrogram.onnx` | https://github.com/dscripka/openWakeWord/releases/download/v0.5.1/melspectrogram.onnx | 1 087 958 | `ba2b0e0f8b7b875369a2c89cb13360ff53bac436f2895cced9f479fa65eb176f` | mel-фронтенд (32 бина, шаг 10 мс) |
| `embedding_model.onnx` | https://github.com/dscripka/openWakeWord/releases/download/v0.5.1/embedding_model.onnx | 1 326 578 | `70d164290c1d095d1d4ee149bc5e00543250a7316b59f31d056cff7bd3075c1f` | Google speech embedding: 96-мерный вектор на 760 мс |
| `hey_jarvis_v0.1.onnx` | https://github.com/dscripka/openWakeWord/releases/download/v0.5.1/hey_jarvis_v0.1.onnx | 1 271 370 | `94a13cfe60075b132f6a472e7e462e8123ee70861bc3fb58434a73712ee0d2cb` | KWS-классификатор «hey jarvis» (эталон/отладка) |
| `silero_vad.onnx` | https://github.com/dscripka/openWakeWord/releases/download/v0.5.1/silero_vad.onnx | 1 807 522 | `a35ebf52fd3ce5f1469b2a36158dba761bc47b973ea3382b3186ca15b1f5af28` | Silero VAD v5 (нейросетевой детектор речи) |

Итог `Get-ChildItem` — ровно 4 файла, размеры совпадают с ожидаемыми (это же и проверка целостности:
у релизов openWakeWord стабильные артефакты). Все четыре загружены по одному разу, без повторных скачиваний.

**Как проверить целостность:**

```powershell
$dir = Join-Path $env:APPDATA "Molviflow\models"
Get-ChildItem $dir -Filter *.onnx | ForEach-Object {
    "{0}  {1}  {2}" -f $_.Name, $_.Length, (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower()
}
```

**Как переустановить (идемпотентно):** файл скачивается только если его нет или размер не совпадает;
`curl.exe -L --fail --connect-timeout 20 --max-time 180`, одна повторная попытка при ошибке.

---

## 2. Где ищутся модели

Каталог `%APPDATA%\Molviflow\models` (Windows: `Roaming`, не `Local`) уже используется
`vad.rs::discover_silero_model()` и должен использоваться `wakeword.rs` для mel/embedding/keyword.
Рекомендуемая раскладка:

```
%APPDATA%\Molviflow\models\
    melspectrogram.onnx      # общие, обязательны
    embedding_model.onnx     # общие, обязательны
    hey_jarvis_v0.1.onnx     # один или несколько KWS-классификаторов
    <keyword>.onnx           # имя файла = имя ключевого слова (см. §9)
    silero_vad.onnx          # VAD
```

Отсутствие `melspectrogram.onnx` / `embedding_model.onnx` — фатально для KWS (каскад не собрать);
отсутствие `silero_vad.onnx` — деградация до энергетического VAD (как сейчас в `vad.rs`, см. §8);
отсутствие keyword-моделей — KWS просто выключен, остальное приложение работает.

---

## 3. Каскад

```
микрофон 16 kHz mono i16
   │  (опционально) Silero VAD: отсечка тишины, кадры 30 мс
   ▼
[melspectrogram.onnx]   1280 новых сэмплов (80 мс) → 8 новых mel-кадров (32 бина)
   ▼  mel = mel/10 + 2
[embedding_model.onnx]  окно 76 mel-кадров (760 мс) → 96-мерный вектор
   ▼  1 эмбеддинг на 80 мс, храним 16 последних (1.28 с)
[<keyword>.onnx]        [1,16,96] → score 0..1
   ▼
порог (0.5) + «терпение» (2–3 кадра подряд) → триггер
```

Ключевые инварианты:
* аудио — **16 кГц, моно, i16**; в mel-модель значения i16 передаются как `f32` **без деления на 32768** (см. §5);
* mel и embedding — общие для всех keyword-моделей, считаются один раз;
* на входе keyword-модели всегда 16 последовательных эмбеддингов = 1.28 с истории.

---

## 4. Контракт I/O (измерено onnxruntime)

### 4.1 `melspectrogram.onnx` — mel-фронтенд

| | имя | тип | форма | примечание |
|---|---|---|---|---|
| вход | `input` | `float32` | `[batch, samples]` | **обе размерности динамические**; `samples >= 512` |
| выход | `output` | `float32` | `[1, 1, F, 32]` | `F` — число кадров, 32 — mel-бина; это **не** `[F,32]`, нужен squeeze |

* `F = (samples - 512) // 160 + 1` при `samples >= 512`. Формула проверена перебором `samples = 512..3000`
  (2489 значений) — **0 расхождений**.
* `samples < 512` → ошибка ONNX (`Invalid input shape` в Conv): окно mel = 512 сэмплов (32 мс), hop = 160 (10 мс), без padding.
* Значения — логарифмическая шкала (дБ): цифровая тишина даёт ровно `-100.0`, речь в int16-шкале ≈ `-20..+105`.
* dtype: **только `float32`**. `float16`, `float64`, `int16`, `int32` — отвергаются ORT.
* batch динамический: `[2, 1760]` → `[2, 1, 8, 32]` (можно батчить, для стрима не нужно).

### 4.2 `embedding_model.onnx` — speech embedding

| | имя | тип | форма | примечание |
|---|---|---|---|---|
| вход | `input_1` | `float32` | `[batch, 76, 32, 1]` | `batch` динамический, **76 фиксировано** |
| выход | `conv2d_19` | `float32` | `[batch, 1, 1, 96]` | squeeze → 96 значений |

* ровно 76 кадров: 75, 77, 60 → ошибка `Got invalid dimensions`;
* batch=2 работает → `[2,1,1,96]`.

### 4.3 `hey_jarvis_v0.1.onnx` — keyword-классификатор

| | имя | тип | форма | примечание |
|---|---|---|---|---|
| вход | `x.1` | `float32` | `[1, 16, 96]` | ровно 16 × 96; 15 и 17 → ошибка |
| выход | `53` | `float32` | `[1, 1]` | sigmoid, 0..1 |

> ⚠️ **Имена входов/выходов зависят от модели.** У `hey_jarvis_v0.1` это `x.1` / `53`, у других
> keyword-моделей — иные. Никогда не хардкодить эти строки: брать `session.inputs()[0].name` и
> `session.outputs()[0].name`. Так же динамически читать число кадров: `shape[1]` входа (16).
> Это совпадает с upstream: `model_inputs[mdl] = session.get_inputs()[0].shape[1]`.

### 4.4 `silero_vad.onnx` — VAD

| | имя | тип | форма |
|---|---|---|---|
| вход | `input` | `float32` | `[batch, sequence]` (480 или 512 сэмплов @16k) |
| вход | `sr` | `int64` | скаляр `[]`, значение 16000 |
| вход | `h` | `float32` | `[2, batch, 64]` |
| вход | `c` | `float32` | `[2, batch, 64]` |
| выход | `output` | `float32` | `[batch, 1]` — вероятность речи |
| выход | `hn` | `float32` | `[2, batch, 64]` — новое `h` |
| выход | `cn` | `float32` | `[2, batch, 64]` — новое `c` |

Это **v5-модель с раздельными состояниями h/c** (никакого `state`!). Вход VAD нормируется в `[-1, 1]`
(делить на 32767) — в отличие от mel-ветки. Подробности и важное расхождение с `vad.rs` — в §8.

---

## 5. Семантика mel-фронтенда (проверено)

1. **Шкала входа — int16.** Значения `i16` (`-32768..32767`) передаются как `f32` как есть.
   Внутри mel-модели уже логарифм, поэтому громкость влияет аддитивно (дБ), а не пропорционально.
   *Измерено:* на чистом позитиве (TTS «Hey Jarvis») глобальное усиление от `1e-5` до `100x` относительно
   int16-шкалы сохраняло score ≥ 0.998 — каскад громкостно-устойчив. Но **контракт upstream — именно
   int16-шкала**, и отклоняться без причины не стоит: эмбеддинги уезжают на ~27 % по норме, на пограничных
   и шумных примерах это может стоить ложных срабатываний или пропусков.
2. **Число кадров:** `F = (n - 512) // 160 + 1`. Примеры: 512 → 1, 640 → 1, 672 → 2, **1280 → 5**,
   **1760 → 8**, 12800 → 77, 16000 → 97.
3. **Стриминг:** на каждый блок 1280 новых сэмплов mel считается по **последним 1760 сэмплам**
   (`1280 + 3*160 = 1760`) — это даёт ровно **8 новых кадров** = `1280/160`.
   Если считать mel только по 1280 сэмплам, получится 5 кадров и потеряются первые 3 кадра окна —
   просадка качества и рассинхрон кэша. В upstream: `_streaming_melspectrogram()` режет
   `raw_data_buffer[-n_samples-160*3:]`.
4. **Нормализация перед embedding:** `mel = mel / 10 + 2` — единственная обязательная трансформация.
   Тишина: `-100 → -8.0`. Диапазон после трансформации для речи ≈ `[-8, +12]`.
5. **Инициализация буферов (как в upstream):** mel-буфер стартует как `ones((76,32))` (не нули и не `-8`),
   буфер эмбеддингов — из 4 с шума; первые 5 предсказаний принудительно обнуляются. Для Rust достаточно
   нулей в mel-буфере, но при погоне за совместимостью с upstream — `1.0`.

---

## 6. Потоковый конвейер (точные буферы)

Состояние на один канал:

| Буфер | Размер | Смысл |
|---|---|---|
| `raw` | ≥1760 сэмплов (лучше ring на 10 с) | сырое i16-аудио для «хвоста» mel |
| `mel_buf` | до 970 × 32 (10 с) | mel-кадры после `/10+2` |
| `feat_buf` | до 120 × 96 | эмбеддинги, 1 на 80 мс |
| `pred_hist` | 30 | история скоров для «терпения» |

Алгоритм на каждый блок 1280 сэмплов (80 мс):

1. дописать блок в `raw`;
2. `spec = mel(raw[-1760:])` → `(8, 32)`; `spec = spec/10 + 2`;
3. `mel_buf.extend(spec)`, обрезать до последних 970 кадров;
4. `emb = embedding(mel_buf[-76:])` → 96; `feat_buf.push(emb)`, обрезать до 120;
5. `score = keyword(feat_buf[-16:])` → 0..1 (пока в `feat_buf` меньше 16 векторов — 0.0);
6. триггер: `score >= 0.5` на 2–3 кадрах подряд (аналог oww `patience`), затем cooldown,
   чтобы не срабатывать на продолжении фразы.

Задержка обнаружения: 1.28 с истории + до 80 мс блока ≈ **1.3–1.4 с** от начала фразы до триггера.

---

## 7. Результаты проверки (реальные прогоны)

Методика: 16 кГц моно i16; паддинг 1 с тишины с обеих сторон; потоково блоками по 1280 сэмплов; порог 0.5.

| Материал | Модель | max score |
|---|---|---|
| TTS (SAPI Zira, en-US) «Hey Jarvis» | `hey_jarvis_v0.1` | **0.9987** |
| TTS (SAPI David, en-US) «Hey Jarvis» | `hey_jarvis_v0.1` | 0.9984 |
| TTS «Hey Jarvis, what is the weather today» | `hey_jarvis_v0.1` | 0.9988 |
| TTS «Jarvis» (без «hey») | `hey_jarvis_v0.1` | 0.9978 |
| Эталонный клип oww `hey_mycroft_test.wav` | `hey_mycroft_v0.1` (контроль, временно) | **1.0000** |
| TTS «Hey Jarvis» с русским акцентом (SAPI Irina) | `hey_jarvis_v0.1` | 0.0258 |
| Тишина 3 с | `hey_jarvis_v0.1` | 0.0000 |
| Тон 440 Гц 3 с | `hey_jarvis_v0.1` | 0.0038 |
| Белый шум σ=1000, 8 реализаций | `hey_jarvis_v0.1` | 0.07…0.20 (медиана 0.15) |
| Реальная речь без wake word (8.7 с) | `hey_jarvis_v0.1` | 0.0001 |
| Реальная речь, 34.5 с | `hey_jarvis_v0.1` | 0.0006 |
| Чужой keyword: TTS «Hey Mycroft» | `hey_jarvis_v0.1` | 0.0002 |

Выводы:
* конвейер **корректен**: эталонный клип с парной моделью даёт ровно 1.0000, кросс-проверка чужой моделью — 0;
* TTS-позитив детектируется уверенно (0.998), но русский акцент в английском «Hey Jarvis» — 0.026.
  Это не баг: модель обучена на английском. Отсюда правило — sanity-тесты делать на реалистичном аудио
  носителя языка, а не на первом доступном синтезаторе;
* белый шум — «плохой негатив» (0.07–0.20); реальная речь/музыка дают ≈0. Поэтому VAD-гейт перед KWS
  оправдан (и предусмотрен архитектурой), а порог надо валидировать на реальных записях;
* производительность (CPU, 1 поток, ноутбучный процессор): mel ≈ 0.09 мс, embedding ≈ 2.5 мс,
  keyword ≈ 0.06 мс на блок 80 мс → **≈2.7 мс / 80 мс ≈ 3 % одного ядра** при 100 % непрерывной работе.
  Доминирует embedding; при необходимости его можно вызывать раз в 2 блока (ценой задержки).

### Reference-реализация (numpy + onnxruntime) — проверенная

```python
import os, wave
import numpy as np, onnxruntime as ort

MDIR = os.path.join(os.environ["APPDATA"], "Molviflow", "models")
so = ort.SessionOptions(); so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_DISABLE_ALL
mel = ort.InferenceSession(os.path.join(MDIR, "melspectrogram.onnx"),  so, providers=["CPUExecutionProvider"])
emb = ort.InferenceSession(os.path.join(MDIR, "embedding_model.onnx"), so, providers=["CPUExecutionProvider"])
kw  = ort.InferenceSession(os.path.join(MDIR, "hey_jarvis_v0.1.onnx"), so, providers=["CPUExecutionProvider"])
MI, EI = mel.get_inputs()[0].name, emb.get_inputs()[0].name
KI = kw.get_inputs()[0].name        # имена НЕ хардкодить в Rust — брать из сессии

def load16k(path):                  # 16 kHz mono 16-bit PCM
    with wave.open(path, "rb") as f:
        assert f.getframerate() == 16000 and f.getnchannels() == 1 and f.getsampwidth() == 2
        return np.frombuffer(f.readframes(f.getnframes()), dtype=np.int16)

class OWW:
    """Точная копия openwakeword.utils.AudioFeatures + keyword-модель."""
    def __init__(self):
        self.mel_buf = np.ones((76, 32), np.float32)      # upstream: ones((76,32))
        self.feat    = np.zeros((0, 96), np.float32)
        self.raw, self.acc = [], 0
    def push(self, block):                                # block: int16, len == 1280
        self.raw.extend(block.tolist()); self.acc += len(block)
        if self.acc < 1280:
            return
        # mel по ПОСЛЕДНИМ 1760 сэмплам -> ровно 8 новых кадров
        seg  = np.array(self.raw[-1760:], dtype=np.int16).astype(np.float32)[None, :]
        spec = np.squeeze(mel.run(None, {MI: seg})[0]) / 10.0 + 2.0       # (8, 32)
        self.mel_buf = np.vstack((self.mel_buf, spec))[-970:]
        w = self.mel_buf[-76:]
        if w.shape[0] == 76:
            e = emb.run(None, {EI: w[None, :, :, None].astype(np.float32)})[0]
            self.feat = np.vstack((self.feat, np.squeeze(e)))[-120:]
        self.acc = 0
    def score(self):
        if self.feat.shape[0] < 16:
            return 0.0
        return float(kw.run(None, {KI: self.feat[-16:][None].astype(np.float32)})[0][0][0])

audio = np.concatenate([np.zeros(16000, np.int16), load16k(PATH), np.zeros(16000, np.int16)])
p, scores = OWW(), []
for i in range(0, len(audio) - 1280 + 1, 1280):
    p.push(audio[i:i+1280]); scores.append(p.score())
print("max:", max(scores), "trigger:", max(scores) >= 0.5)
```

---

## 8. Silero VAD: контракт и ⚠️ расхождение с текущим `vad.rs`

Модель — silero-vad **v5** (в комплекте openWakeWord v0.5.1): раздельные рекуррентные состояния `h`/`c`
формы `[2,1,64]`. Именно так её вызывает upstream (`openwakeword/vad.py`): `input`, `sr`, `h`, `c`.

* длина блока: upstream по умолчанию **480 сэмплов (30 мс)**; `vad.rs` использует 512 (32 мс) — **обе работают**
  (проверено; 256/480/512/1024 принимаются, 128 — ошибка Conv);
* нормировка входа: `[-1, 1]`, т.е. `samples / 32767.0` (**не** int16-шкала, в отличие от mel-ветки);
* проверено на реальной речи (`hey_mycroft_test.wav`): max 0.992 / mean 0.821 при 480 и max 0.997 / mean 0.850
  при 512; тишина: max 0.043 / mean 0.025. Модель рабочая.

**⚠️ Важно (вне зоны правки этой задачи):** `crates/molvi-core/src/vad.rs` определяет v5 по наличию входа
с именем `state` (`vad.rs:141`) и строит один тензор `[2,1,128]` (`vad.rs:250`) — это старый v4-style экспорт.
У этого файла никакого `state` нет, поэтому `is_v5 = false` → выполняется v4-ветка → `session.run` падает →
**тихий откат на энергетический VAD**. То есть с этим `silero_vad.onnx` нейросетевой VAD сейчас не
активируется вообще. Правильно: детектировать v5 по паре `h`/`c`, вести два тензора `[2,1,64]` и обновлять
их из выходов `hn`/`cn` (а `state`-вариант оставить как fallback для v4-файлов). Проверить, что VAD реально
нейросетевой, можно по `is_neural()` и логу «Loaded Silero VAD (v5/v6)».

---

## 9. Русская модель «Молви» / «Войка»: публичной нет

Поиск (2026-11-07): HuggingFace Models API (`openwakeword`, `wakeword`, `molvi`, `russian wake`),
GitHub repository search (`openwakeword russian`, `молви`, `wakeword ru`), обычный веб-поиск.

**Итог: готовой openWakeWord-совместимой модели для русского «Молви»/«Войка» в открытом доступе нет.**
Upstream прямо пишет, что поддерживается только английский (`README.md → Language Support`).
Что удалось найти вместо этого:

| Источник | Что это | Пригодность |
|---|---|---|
| https://github.com/ValentinLevitov/timoshka-wake-word | рецепт обучения русского «Тимошка» (`timoshka_config.yaml`, ноутбук, `voice_convert.py`); весов в репозитории нет | шаблон для обучения своей модели |
| https://github.com/splastunov/microwakeword-ru-model-train | русская модель `Kuza.tflite` (microWakeWord, **TFLite**) | не подходит: нужен ONNX-формат openWakeWord |
| https://github.com/ha-homelab/ha-echomuse (`docs/russian-wake-word.md`) | приватная русская ONNX-модель «Привет, Мышка», обучена на frozen-фичах oww; веса не опубликованы | подтверждает, что путь работает |
| https://github.com/GiviMAD/rustpotter | другой движок wake word (Rust), свои модели | другая архитектура, к oww-каскаду не подключается |

### 9.1 Как подложить свою модель (drop-in)

1. Обучить/сконвертировать классификатор (см. 9.2).
2. Положить файл в `%APPDATA%\Molviflow\models\` с именем **равным ключевому слову**, например
   `molvi.onnx` или `voyka.onnx` — стем имени файла и есть метка (так делает upstream:
   `os.path.splitext(os.path.basename(path))[0]`).
3. Требования к файлу (жёстко, иначе каскад упадёт):
   * вход: `float32 [1, 16, 96]` — 16 подряд эмбеддингов из `embedding_model.onnx` (сырые значения,
     без дополнительной нормировки);
   * выход: `float32 [1, 1]` — score 0..1 (sigmoid);
   * имя входа/выхода — любое (читать динамически), opset ≤ 16, CPUExecutionProvider;
   * никаких `state`/RNN-состояний: модель должна быть stateless (вся история — в 16×96).
4. Проверить свой файл скриптом из §7, подставив путь: нормальный позитив ≥ 0.9, тишина/чужая речь < 0.1.
5. Порог: начинать с 0.5 и валидировать на записях; «терпение» 2–3 кадра резко снижает ложные срабатывания.

### 9.2 Как обучить модель под русское слово

* Официальный путь — `notebooks/training_models.ipynb`:
  https://github.com/dscripka/openWakeWord/blob/v0.5.1/notebooks/training_models.ipynb
* Генерация синтетики: `docs/synthetic_data_generation.md` +
  https://github.com/dscripka/synthetic_speech_dataset_generation (`piper-sample-generator`; для русского —
  русские голоса Piper, что и делает пример «Тимошки»).
* Негативы: сотни часов речи/шума/музыки (у upstream ~30 000 ч). Для домашнего использования достаточно
  десятков часов + аугментации (RIR, фоновый шум).
* Конфиг: `python openwakeword/train.py --training_config timoshka_config.yaml` — в `timoshka_config.yaml`
  показан рабочий рецепт для русского слова (включая `custom_negative_phrases`).
* Финал: экспорт в ONNX с сигнатурой `[1,16,96] → [1,1]` (в ноутбуке — `torch.onnx.export` после обучения).

### 9.3 Custom verifier models (персональный фильтр поверх базовой модели)

Дополнительный слой: логистическая регрессия на тех же 96-мерных фичах, отличает **голос конкретного
пользователя**. Полезен, когда базовая модель ловит ложные срабатывания на чужую речь.
Обучение: `openwakeword.train_custom_verifier(...)` → файл `model.pkl`; подключение:
`Model(custom_verifier_models={"molvi": "verifier.pkl"}, custom_verifier_threshold=0.3)`.
Для Rust это означало бы: при score ≥ порога дополнительно прогнать эквивалент `.pkl` — понадобится либо
ONNX-экспорт логистической регрессии, либо собственный инференс коэффициентов.
Документация: https://github.com/dscripka/openWakeWord/blob/v0.5.1/docs/custom_verifier_models.md

---

## 10. Лицензии

| Компонент | Лицензия | Следствие |
|---|---|---|
| Код openWakeWord | **Apache-2.0** | можно использовать в приложении, сохранять NOTICE |
| Предобученные модели openWakeWord (mel, embedding, hey_jarvis, …) | **CC BY-NC-SA 4.0** | ⚠️ **некоммерческое** использование + share-alike; для коммерческого продукта нужна своя модель |
| Silero VAD | **MIT** | ограничений почти нет, сохранить копирайт |
| Google speech_embedding (основа `embedding_model.onnx`) | Apache-2.0 | ок |

Практический вывод: `hey_jarvis_v0.1.onnx` — отладочная/демо-модель. Для продукта с русским ключевым
словом модель надо обучить самостоятельно (§9.2): тогда её лицензия определяется использованными
TTS/датасетами, а не CC BY-NC-SA.

---

## 11. Troubleshooting

| Симптом | Причина | Лечение |
|---|---|---|
| `Invalid input shape: {N}` от mel | `N < 512` | всегда подавать ≥512 сэмплов (в стриме — 1760) |
| mel даёт 5 кадров вместо 8 | в модель подали 1280 вместо последних 1760 | mel по `raw[-1760:]`, затем 8 кадров |
| `Got invalid dimensions for input` от embedding | не 76 кадров | окно строго 76 (76 × 10 мс = 760 мс) |
| то же от keyword-модели | не 16 эмбеддингов | накапливать 16, до этого score = 0.0 |
| ORT: `Unexpected input data type` | подали int16/float64 | конвертировать в `float32`, значения i16 сохранить |
| score ≈ 0 на явном «Hey Jarvis» | русский акцент / сильный шум / не тот keyword | проверить на en-US TTS и реальном аудио; см. §7 |
| score «прыгает» 0.00/0.02 на шуме | шум — OOD-негатив | VAD-гейт + порог 0.5 + patience ≥ 2 |
| `silero_vad.onnx` не грузится, «v4» в логе | `vad.rs` ищет вход `state`, а у v5 — `h`/`c` | см. §8: перейти на h/c, состояния `[2,1,64]`, обновлять из `hn`/`cn` |
| VAD «молчит» на речи | неверная шкала входа (int16 вместо `/32767`) | VAD-ветка нормируется в `[-1,1]`, mel-ветка — нет |
| Модель не находится | лежит не в `%APPDATA%\Molviflow\models` | проверить `Get-ChildItem`; путь с `Roaming`, не `Local` |
| `onnxruntime` не ставится | нет pip/сети | `python -m pip install onnx onnxruntime`; при провале — venv в `%TEMP%`, либо проверять только через `onnx` (структура графа без инференса) |

---

## 12. Воспроизведение проверки

```powershell
# 1) целостность
Get-ChildItem (Join-Path $env:APPDATA "Molviflow\models") -Filter *.onnx |
  ForEach-Object { "{0} {1} {2}" -f $_.Name, $_.Length,
    (Get-FileHash $_.FullName -Algorithm SHA256).Hash.ToLower() }

# 2) I/O контракт
python -c "import onnxruntime as ort, os, glob; [print(os.path.basename(p), [(i.name,i.shape) for i in ort.InferenceSession(p).get_inputs()], [(o.name,o.shape) for o in ort.InferenceSession(p).get_outputs()]) for p in glob.glob(os.path.join(os.environ['APPDATA'],'Molviflow','models','*.onnx'))]"

# 3) sanity-прогон каскада: скрипт из §7
```
