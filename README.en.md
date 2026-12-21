# Molvi Flow

[Русский](README.md) · [Website](https://ushmask.github.io/molvi-flow/) · [Release notes](https://github.com/UshMask/molvi-flow/releases) · [Roadmap](ROADMAP.md)

**Free, open-source voice typing for Windows.** Place the cursor in a message, email or note and hold **Right Alt**. Watch the live draft above the floating microphone. Release the key to insert the text.

Sber’s **GigaAM v4** recognises Russian and English on your PC. Once the model is installed, local dictation works offline without an API key or subscription. The Windows interface is in Russian.

**[Download the Windows MSI](https://github.com/UshMask/molvi-flow/releases/download/v0.1.10/MolviFlow-0.1.10-windows-x64-setup.msi)** · [Portable ZIP](https://github.com/UshMask/molvi-flow/releases/download/v0.1.10/MolviFlow-0.1.10-windows-x64.zip) · [MSI SHA-256](https://github.com/UshMask/molvi-flow/releases/download/v0.1.10/MolviFlow-0.1.10-windows-x64-setup.msi.sha256) · [ZIP SHA-256](https://github.com/UshMask/molvi-flow/releases/download/v0.1.10/SHA256SUMS.txt)

[Try the demo without microphone access](https://ushmask.github.io/molvi-flow/#demo) · [Windows dictation guide (in Russian)](https://ushmask.github.io/molvi-flow/compare.html) · [Recognition and dictionary checks](docs/ASR-BENCHMARK.md) · [Contributing](CONTRIBUTING.md)

![Live text above the Molvi Flow microphone](docs/media/draft.png)

Move the floating controls to a screen edge, hide the draft while speaking, or save a spelling correction for one app. Recognition, editing and translation are configured separately. Cloud editing or translation can send text to a provider even when recognition runs locally.

**[Android 8+ beta 0.1.4](https://github.com/UshMask/molvi-flow/releases/download/v0.1.4/MolviFlow-0.1.4-android.apk)** · [SHA-256 checksums](https://github.com/UshMask/molvi-flow/releases/download/v0.1.4/SHA256SUMS.txt)

The experimental phone app supports offline Russian notes with GigaAM v3 and microphone streaming to a paired Windows PC. It installs alongside development builds and has its own data.

## What’s new in 0.1.10

Use the clock on the compact island to edit a recent phrase, copy a fragment or compare the original with a styled version. Press **Alt + H** to search history, **Enter** to edit and **Ctrl + Enter** to save. Test a dictionary rule on a sample phrase before using it in an app.

Open **…** for translation and editing. Drag the island to any screen edge. Hover over the tab to expand it or pin the controls to keep them visible. In **Settings → Appearance**, turn off automatic collapse or select a light or dark theme for all windows.

![Light theme and island settings](docs/media/appearance-light.png)

## Corrections and dictionary

Correct the last phrase from the home screen and optionally update its history entry. After a short edit you can save a replacement for one Windows app or all apps. The dictionary can also suggest recurring terms from the last 100 dictations. Choose which terms to keep.

![Local dictionary suggestions](docs/media/words.png)

## First dictation

1. Close any running copy from the system tray. If the previous EXE installer registered Molvi Flow, uninstall it in Windows Settings first. This preserves your profile and models. Run the MSI and open Molvi Flow from Start. For the portable edition, extract the entire ZIP and run `molvi-desktop.exe`. Keep DirectML.dll and the other files together.
2. Open **Пример без микрофона** to explore the demo without recording. Choose **К настройке** to return to setup. If the model is already installed, setup opens directly at the trial. Choose whether to keep local history.
3. Choose **Скачать модель** to get GigaAM v4 (about 243 MB). A complete local model folder can also be imported. During setup, **Изменить** lets you choose a shortcut, hold or toggle mode, direct insertion or clipboard output, and noise suppression. Local dictation works without an API key after setup.
4. Choose **Записать фразу**, read the sample and compare the transcript. The test stays in the wizard. Click **Готово**, open Notepad and use your shortcut. With clipboard output, paste with Ctrl+V. Press Esc to cancel.

![First-run keyboard and microphone settings](docs/media/quick-mic.png)

## Everyday controls

| Action | How |
| --- | --- |
| Move the floating microphone | Drag any button, including the microphone. Use the pin to keep it visible. |
| Edit or translate selected text | Open the action bar with Alt + U. Configure a local model or a cloud provider first. |
| Retrieve text after an insertion failure | Open the home screen or history with Alt + H. Check what already reached the field before pasting again. |
| Check for updates | Open **Настройки → Приложение → Обновления и сведения** and select **Проверить сейчас**. Enable **Проверять при запуске** to check on startup. Installation requires confirmation. |

## Privacy, updates and troubleshooting

Local recognition keeps audio on your computer. Optional cloud recognition sends audio to the selected provider. Cloud translation and editing may send text even with local recognition. Text history defaults to 30 days. Disabling history leaves previous entries intact. The most recent result stays in memory for recovery. See the [data guide in Russian](PRIVACY.md).

This beta has no Windows publisher certificate. Compare `Get-FileHash .\MolviFlow-0.1.10-windows-x64-setup.msi -Algorithm SHA256` with the published checksum. If Windows reports missing MSVCP140 or VCRUNTIME140 files, install [Microsoft Visual C++ x64](https://aka.ms/vc14/vc_redist.x64.exe).

The built-in beta channel checks an Ed25519 signature before updating the executable. Use the installer or a fresh ZIP for changes to other components. User settings, history and models are stored separately under `%APPDATA%\Molviflow`.

[Ask a setup question](https://github.com/UshMask/molvi-flow/discussions/categories/q-a) or [report a bug](https://github.com/UshMask/molvi-flow/issues/new/choose) using invented text. Omit keys, recordings, databases and private screenshots. [Report a vulnerability privately](https://github.com/UshMask/molvi-flow/security/advisories/new).

## Build from source

On Windows x64 use Rust 1.96.0 with the MSVC toolchain, Visual Studio C++ Build Tools, Windows SDK, Git and Python 3.11+. Run `cargo test --workspace --locked` and `cargo build --release --locked -p molvi-desktop`. See [CONTRIBUTING](CONTRIBUTING.md) for packaging and checks.

Project code is available under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE). Third-party components and model weights have [separate terms](THIRD_PARTY_NOTICES.md).
