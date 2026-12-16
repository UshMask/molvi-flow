# Модели Molvi Flow

Сверено 13 декабря 2026 года. Здесь указаны источники файлов и лицензии, заявленные их авторами. У каждой модели, преобразованного файла, словаря и движка могут быть свои условия. Перед включением весов в релиз проверьте условия для конкретной ревизии и приложите необходимые уведомления. [Инвентарь библиотек](architecture/DEPENDENCY_LICENSES.md) ведётся отдельно.

## Установка с диска

В быстром мастере на шаге «Подготовка» нажмите **«Установить с диска…»**. В разделе «Настройки → Распознавание» выберите нужную версию и нажмите **«Выбрать файл ONNX…»**. Укажите один из файлов этой модели. Программа ищет остальные файлы в той же папке. Для каждой версии нужен полный комплект из указанной ниже ревизии.

| Выбор в Molvi Flow | Файлы в одной папке |
| --- | --- |
| GigaAM v4 RNN-T INT8 | «v4_rnnt_encoder.int8.onnx», «v4_rnnt_advance.onnx», «v4_rnnt_e2e_tokenizer.model» из [rnnt](https://huggingface.co/ai-babai/gigaam-v4-onnx/tree/b383b237364db47ff2e0682cde51be5396c97b7b/rnnt) и «preprocessor.onnx» из [ctc-e2e](https://huggingface.co/ai-babai/gigaam-v4-onnx/tree/b383b237364db47ff2e0682cde51be5396c97b7b/ctc-e2e) в одной папке |
| GigaAM v4 CTC FP32 | «model.onnx», «preprocessor.onnx», «tokens.txt» из той же папки ctc-e2e |
| GigaAM v4 CTC INT8 | `model.int8.onnx`, `preprocessor.onnx`, `tokens.txt` |
| GigaAM v3 CTC | `v3_e2e_ctc.int8.onnx`, `v3_e2e_ctc_vocab.txt` |
| GigaAM Multilingual v2 | `multilingual_v2_rnnt_encoder.int8.onnx`, `multilingual_v2_rnnt_advance.onnx`, `multilingual_v2_rnnt_e2e_vocab.txt` |

При импорте приложение копирует файлы, сверяет размер и SHA-256 с манифестом и только после проверки всего комплекта устанавливает их. Импорт работает без сети. Сохраните исходные имена и распакуйте архив заранее. Если проверка не прошла, сверьте версию и состав папки. Для загрузки через интернет нажмите **«Повторить загрузку»**. Для GigaAM v4 рекомендуется устройство «Авто».

## Распознавание речи

[Манифесты Windows](../crates/molvi-core/src/model_manager.rs) задают URL, размеры и SHA-256. В [общем модуле Android](../android/engine/src/main/kotlin/com/molviflow/engine/Contracts.kt) закреплены те же файлы v3. Файлы загружаются отдельно от исходного кода. Загрузка обращается к указанному хосту, а распознавание установленной локальной моделью выполняется на устройстве.

| Модель | Файлы и источник | Заявленные условия |
|---|---|---|
| GigaAM v3 E2E CTC INT8 | [Релиз Inhum/voica-win](https://github.com/Inhum/voica-win/releases/tag/model-gigaam-v3-e2e-ctc-int8-1) содержит `v3_e2e_ctc.int8.onnx` и `v3_e2e_ctc_vocab.txt`. [Происхождение и хеши](../licenses/GigaAM-v3/MODEL.txt) совпадают с манифестом Windows по именам, размерам и SHA-256. | [Исходная модель ai-sage](https://huggingface.co/ai-sage/GigaAM-v3) и [экспорт istupakov, ревизия 322c3b2](https://huggingface.co/istupakov/gigaam-v3-onnx/tree/322c3b29492673eb7d0b434bfa9dfb8653e34d02) указывают MIT. При отдельной поставке сверьте файлы зеркала с оригиналами и сохраните [лицензию](../licenses/GigaAM-v3/GigaAM-LICENSE.txt). |
| GigaAM v4 E2E CTC INT8 | [Экспорт ai-babai, ревизия b383b23](https://huggingface.co/ai-babai/gigaam-v4-onnx/tree/b383b237364db47ff2e0682cde51be5396c97b7b/ctc-e2e) содержит `model.int8.onnx`, `preprocessor.onnx` и `tokens.txt`. | [Исходная модель](https://huggingface.co/ai-sage/GigaAM-v4) и [карточка экспорта](https://huggingface.co/ai-babai/gigaam-v4-onnx) указывают MIT. |
| GigaAM Multilingual v2 RNN-T | [Экспорт TypeWhisper, ревизия 6d6976b](https://huggingface.co/TypeWhisper/gigaam-multilingual-v2-onnx/tree/6d6976b2e2cd53290f822501b3d68ebcdf5c9bb6) содержит `multilingual_v2_rnnt_encoder.int8.onnx`, `multilingual_v2_rnnt_advance.onnx` и `multilingual_v2_rnnt_e2e_vocab.txt`. | [Карточка экспорта](https://huggingface.co/TypeWhisper/gigaam-multilingual-v2-onnx) указывает MIT и называет исходный чекпойнт `multilingual_v2_rnnt` проекта [GigaAM](https://github.com/salute-developers/GigaAM). |

## Голосовая активация и детектор речи

В [инструкции для Wake Word](WAKE-WORD-MODELS.md) перечислены размеры и SHA-256 эталонных файлов из [openWakeWord v0.5.1](https://github.com/dscripka/openWakeWord/releases/tag/v0.5.1).

- [openWakeWord](https://github.com/dscripka/openWakeWord#license) распространяет код под Apache-2.0, а включённые предобученные модели под [CC BY-NC-SA 4.0](https://creativecommons.org/licenses/by-nc-sa/4.0/). Демонстрационный `hey_jarvis_v0.1.onnx` исключите из коммерческой поставки без отдельного разрешения. Для `melspectrogram.onnx` и `embedding_model.onnx` также проверьте права на точные файлы. Замена одного классификатора не снимает вопрос об общих компонентах.
- Для детектора речи [Silero VAD](https://github.com/snakers4/silero-vad/blob/master/LICENSE) разработчики указывают MIT. В инструкции используется копия `silero_vad.onnx` из релиза openWakeWord. Перед её распространением проверьте соответствие исходному файлу Silero и сохраните уведомление авторов.

## Локальная работа с текстом и озвучивание

- **GGUF.** Пользователь выбирает файл [локальной языковой модели](../crates/molvi-core/src/local_llm.rs). Условия определяются исходной моделью, дообучением и конкретным вариантом квантизации. [Скрипт подготовки движка](../scripts/prepare-local-ai.ps1) использует [llama.cpp b13171](https://github.com/ggml-org/llama.cpp/releases/tag/b13171) и сохраняет [лицензию MIT](https://github.com/ggml-org/llama.cpp/blob/b13171/LICENSE) и уведомление LLVM OpenMP. Веса GGUF этот скрипт не устанавливает.
- **Piper.** Для [озвучивания](../crates/molvi-desktop/src/speech.rs) пользователь задаёт путь к исполняемому файлу и модели голоса. У архивного [rhasspy/piper](https://github.com/rhasspy/piper/blob/master/LICENSE.md) лицензия MIT, у [OHF-Voice/piper1-gpl](https://github.com/OHF-Voice/piper1-gpl) — GPL-3.0. Проверьте происхождение конкретной сборки и её зависимостей. Для каждой пары `.onnx` и `.onnx.json` отдельно изучите [MODEL_CARD голоса](https://github.com/OHF-Voice/piper1-gpl/blob/main/docs/VOICES.md) в [каталоге голосов](https://huggingface.co/rhasspy/piper-voices/tree/main).

## Проверка перед выпуском

Зафиксируйте источник, ревизию, хеш и условия каждого включённого файла. Проверьте содержимое архива, установщика и APK на попадание тестовых моделей, голосов и записей. Если происхождение или права на распространение не удалось подтвердить, исключите эти файлы из пакета до уточнения.
