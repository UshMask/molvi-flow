# Third-party notices

Original MolviFlow code is available under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Third-party code, artwork, binaries and model weights retain their own terms. Keep this document, both project licenses and the applicable files in [licenses/](licenses/) with redistributed builds.

## Voica and Fluent System Icons

Portions of the text rules, filler handling, quotation formatting, term correction, clipboard handling and model manifests derive from [Voica](https://github.com/Inhum/voica-win). The [original MIT notice](licenses/Voica/LICENSE) credits Ivan Ushakov, copyright 2026. It was preserved from the Voice Translate source tree at revision `1670635c28b5d7757c2030c62f6fa55bb9ca1de9`.

The desktop SVGs `checkmark`, `dismiss`, `mic`, `pin`, `settings`, `sparkle` and `translate` use paths from [Fluent System Icons](https://github.com/microsoft/fluentui-system-icons/tree/9bfae3d782fda4c8764f2128cec4d0dda160b283) via Voica. [MIT notice](licenses/FluentSystemIcons/LICENSE), copyright 2020 Microsoft Corporation. The collapse control (`fold-preview.svg`) and radial gradient (`voice-halo.svg`) were drawn in SVG for this project. The magnifier (`search.svg`) is a circle and line introduced in project commit `1907b20`. Its earlier origin is unverified.

## Tabler Icons

The desktop files under `ui/icons/tabler` and the Android `tabler_*` vector drawables are adapted from [Tabler Icons 3.34.1](https://github.com/tabler/tabler-icons/tree/v3.34.1), copyright 2020–2024 Paweł Kuna. [MIT license](licenses/Tabler-Icons-MIT.txt). Changes cover stroke styling and Android vector resource conversion.

## Molvi Flow artwork

The project’s November 2026 image generation brief specified a mint waveform over a rounded blue slate badge for the Windows icon. The 64 × 64 frame of `assets/molvi-flow.ico` matches `ui/icons/molvi-flow.png` pixel for pixel. The brief documents the design intent. The original generation output and a complete export record have not been independently verified.

## Native runtimes and UI

| Component | Source and accompanying notices |
| --- | --- |
| Slint 1.18.1 | [Slint Royalty-Free License 2.0](licenses/Slint-Royalty-free-2.0.md). The desktop app displays the official `AboutSlint` widget in Settings → About. Preserve attribution when redistributing the app under these terms. |
| Rust bindings `ort` and `ort-sys` 2.0.0-rc.15 | [Shared MIT notice](licenses/ort-2.0.0-rc.15/LICENSE-MIT) from both locked crates |
| ONNX Runtime for Windows, default x64 DirectML build selected by `ort-sys` | [Microsoft v1.31.0](https://github.com/microsoft/onnxruntime/tree/v1.31.0) · [MIT](licenses/onnxruntime/1.31.0/LICENSE) · [Third-party notices](licenses/onnxruntime/1.31.0/ThirdPartyNotices.txt) |
| ONNX Runtime for Android, `com.microsoft.onnxruntime:onnxruntime-android` | [Microsoft v1.21.0](https://github.com/microsoft/onnxruntime/tree/v1.21.0) · [MIT](licenses/onnxruntime/1.21.0/LICENSE) · [Third-party notices](licenses/onnxruntime/1.21.0/ThirdPartyNotices.txt) |
| [Microsoft.AI.DirectML 1.15.4](https://www.nuget.org/packages/Microsoft.AI.DirectML/1.15.4) | [Runtime terms](licenses/Microsoft.AI.DirectML-1.15.4/LICENSE.txt) · [Separate code license](licenses/Microsoft.AI.DirectML-1.15.4/LICENSE-CODE.txt) · [Third-party notices](licenses/Microsoft.AI.DirectML-1.15.4/ThirdPartyNotices.txt) |

DirectML is Microsoft-licensed software. Sections 1 and 3 limit redistribution to the permitted application and service scenarios on Windows and Xbox and prohibit standalone distribution. Section 2 describes possible collection and transmission of usage information to Microsoft. Section 6 covers possible update checks. See [Microsoft's privacy statement](https://aka.ms/privacy). The x64 DLL in the reviewed Windows build matches the NuGet package's `bin/x64-win/DirectML.dll` with SHA-256 `9c9e6d822561c6c41b90e6994b3e8857cf1d66dbfb1e0c4c799c7c89b4e92da1`.

## OpenTypeless

Reference project: https://github.com/tover0314-w/opentypeless at `f5ad60298f535e0fff716a749802138ee409dea7`. Its separation of app context, insertion strategies, outcomes and modifier handling informed independent Molviflow implementations. No source module or UI component was copied in this milestone. The reference license is retained for attribution.

```text
MIT License

Copyright (c) 2025 OpenTypeless Contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

```

## Dependencies and model weights

See [the Cargo inventory](docs/architecture/DEPENDENCY_LICENSES.md) for package metadata. Before shipping, check the exact native libraries, any runtime overrides, transitive Cargo and Android dependencies, and their required notices against the final artifacts. The Windows ZIP also includes `licenses/CARGO-WINDOWS.txt`, assembled from the normal Cargo dependency graph for the x64 desktop target, including procedural macros. The appendix maps each package to its notice texts and records the declared license alternatives. It is not a list of symbols linked into the executable.

For packages missing an upstream license file, the appendix uses the standard Apache-2.0 or Boost 1.0 text where declared, or an upstream copy from the packaged revision of [taffy](https://github.com/DioxusLabs/taffy/blob/639f0acdd20f914f847abffbeaa903d66cae4882/LICENSE.md) and [rspolib](https://github.com/mondeja/rspolib/blob/8170d99ebad29d894712ccb3dc6d0be2198d3055/LICENSE). The [taffy notice](licenses/taffy-0.10.1/LICENSE.md) and [rspolib notice](licenses/rspolib-0.1.2/LICENSE) accompany the package.

The separately downloaded [GigaAM v3](https://github.com/salute-developers/GigaAM) E2E CTC int8 files have an inherited [MIT notice](licenses/GigaAM-v3/GigaAM-LICENSE.txt) and [model provenance and hashes](licenses/GigaAM-v3/MODEL.txt) from Voice Translate for the [specified ONNX conversion](https://huggingface.co/istupakov/gigaam-v3-onnx/tree/322c3b29492673eb7d0b434bfa9dfb8653e34d02). Review each model and conversion separately before including weights in a distribution. The `hey_jarvis` demo weights remain subject to CC BY-NC-SA. Do not bundle them commercially without permission.

## Optional local text engine

The Windows CPU distribution under `local-ai/` uses [llama.cpp build b13171](https://github.com/ggml-org/llama.cpp/releases/tag/b13171). Retain the [llama.cpp MIT license](licenses/llama.cpp-b13171/LICENSE-llama.cpp) and [LLVM OpenMP license with LLVM exceptions](licenses/llama.cpp-b13171/LICENSE-LLVM-OpenMP) alongside these binaries. The engine loads a separately supplied GGUF file subject to its own model terms. See [the preparation script](scripts/prepare-local-ai.ps1) for hashes and the file allowlist.

## Local speech quality options

- [kenlm-rs 0.1.0](https://crates.io/crates/kenlm-rs/0.1.0) provides the C++ KenLM query engine and Rust bindings, LGPL-3.0-or-later. See [component notices](licenses/kenlm-rs/LICENSE), [LGPL](licenses/kenlm-rs/COPYING.LESSER.3) and [GPL](licenses/kenlm-rs/COPYING.3). The sources are compiled by Cargo with the local-ai feature.
- [nnnoiseless 0.5.2](https://crates.io/crates/nnnoiseless/0.5.2) implements RNNoise in Rust. See [BSD notice and acknowledgments](licenses/nnnoiseless/COPYING).
- The optional local test file ru.arpa was generated from Russian sentences contributed by [Tatoeba contributors](https://tatoeba.org/en/downloads) ([licensing information](https://tatoeba.org/en/terms_of_use)). The training script lowercases, normalizes, counts and prunes Russian n-grams. Neither the source corpus nor the derived model is embedded in the executable.
