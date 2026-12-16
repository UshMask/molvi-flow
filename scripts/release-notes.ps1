param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [Parameter(Mandatory)][string]$Destination
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$log = Get-Content -Raw -LiteralPath (Join-Path $root 'CHANGELOG.md')
$section = [regex]::Match($log, "(?ms)^## $([regex]::Escape($Version))\s[^\n]*\n(.*?)(?=^## |\z)")
if (!$section.Success) { throw 'Missing changelog entry' }
$url = "https://github.com/UshMask/molvi-flow"
$android = (Get-Content -Raw -LiteralPath (Join-Path $root 'site/android-version.txt')).Trim()
if ($android -notmatch '^\d+\.\d+\.\d+$') { throw 'Invalid Android version' }
$asset = "$url/releases/download/v$Version/MolviFlow-$Version-windows-x64"
@"
**[Скачать MSI для Windows x64]($asset-setup.msi)** · [SHA-256 для MSI]($asset-setup.msi.sha256) · [Переносной ZIP]($asset.zip) · [SHA-256]($url/releases/download/v$Version/SHA256SUMS.txt)

Завершите предыдущую версию через значок в трее. Запустите MSI или распакуйте ZIP целиком в новую папку. Для локальной диктовки установите GigaAM v4 (около 243 МБ) через мастер. Ключ API не требуется.

**[Скачать APK $android для Android 8+]($url/releases/download/v$android/MolviFlow-$android-android.apk) · [SHA-256 для Android]($url/releases/download/v$android/SHA256SUMS.txt)** · [Как подключить телефон к ПК]($url/blob/v$Version/android/PC_EXCHANGE.md)

Экспериментальная версия для телефона «Молви Бета». Локальные заметки используют GigaAM v3. APK устанавливается отдельно от отладочного приложения и не переносит его данные. Проверка на физическом телефоне ещё предстоит.

### Изменения в $Version

$($section.Groups[1].Value.Trim())

При необходимости установите [Microsoft Visual C++ x64](https://aka.ms/vc14/vc_redist.x64.exe). Сверьте SHA-256 перед запуском. У MSI и EXE нет сертификата издателя Windows. Для канала обновлений используется подпись Ed25519.

[Обзор интерфейса](https://ushmask.github.io/molvi-flow/#tour) · [Инструкция со скриншотами]($url/blob/v$Version/docs/quickstart.md) · [English]($url/blob/main/README.en.md) · [Сообщить об ошибке]($url/issues/new/choose)
"@ | Set-Content -LiteralPath $Destination -Encoding utf8NoBOM
