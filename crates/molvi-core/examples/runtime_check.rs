//! Local diagnostics; never sends audio to a network or writes user history.
use molvi_core::{AudioLevelState, AudioRecorder, LocalAsrModel, LocalDevice, LocalEngine};
use serde_json::json;
use std::path::Path;
use std::time::Instant;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--microphone") {
        let mut recorder = AudioRecorder::new(AudioLevelState::new())?;
        recorder.start()?;
        std::thread::sleep(std::time::Duration::from_secs(2));
        let samples = recorder.stop()?;
        println!(
            "Microphone: {} samples, {:.2}s at 16 kHz",
            samples.len(),
            samples.len() as f64 / 16000.0
        );
        anyhow::ensure!(samples.len() > 16000, "No microphone samples captured");
        return Ok(());
    }
    let argument = |name: &str| -> anyhow::Result<Option<&str>> {
        args.iter()
            .position(|arg| arg == name)
            .map(|index| {
                args.get(index + 1)
                    .filter(|value| !value.starts_with("--"))
                    .map(String::as_str)
                    .ok_or_else(|| anyhow::anyhow!("{name} requires a value"))
            })
            .transpose()
    };
    let model = match argument("--model")?.unwrap_or("v3") {
        "v3" => LocalAsrModel::GigaAmV3,
        "v4" => LocalAsrModel::GigaAmV4,
        "multilingual-v2" => LocalAsrModel::MultilingualV2,
        other => anyhow::bail!("Unknown model {other}; use v3, v4, or multilingual-v2"),
    };
    let language = argument("--language")?.unwrap_or("auto");
    let engine = LocalEngine::new()?.for_model(model);
    if args.iter().any(|arg| arg == "--install") {
        let mut last_percent = -10;
        engine
            .ensure_installed(|progress, status| {
                let percent = (progress * 100.0) as i32;
                if percent >= last_percent + 10 || percent == 100 {
                    eprintln!("{percent}% {status}");
                    last_percent = percent;
                }
            })
            .await?;
        if !args
            .iter()
            .any(|arg| matches!(arg.as_str(), "--pcm16" | "--pcm-dir"))
        {
            return Ok(());
        }
    }
    anyhow::ensure!(
        engine.is_installed(),
        "Install GigaAM before running model diagnostics"
    );
    if let Some(directory) = argument("--pcm-dir")? {
        let mut files = std::fs::read_dir(directory)?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "pcm"))
            .collect::<Vec<_>>();
        files.sort();
        anyhow::ensure!(!files.is_empty(), "No .pcm files in {directory}");
        let started = Instant::now();
        engine.ensure_loaded_on(LocalDevice::Cpu)?;
        println!(
            "{}",
            json!({"model": model.id(), "language": language,
            "provider": engine.execution_provider(), "load_ms": started.elapsed().as_secs_f64() * 1000.0})
        );
        for path in files {
            let samples = read_pcm(&path)?;
            let started = Instant::now();
            let text =
                engine.transcribe_samples_with_language(&samples, LocalDevice::Cpu, language)?;
            println!(
                "{}",
                json!({"file": path.file_stem().map(|name| name.to_string_lossy()), "text": text,
                "audio_s": samples.len() as f64 / 16000.0, "inference_ms": started.elapsed().as_secs_f64() * 1000.0})
            );
        }
        return Ok(());
    }
    let samples = argument("--pcm16")?
        .map(|path| read_pcm(Path::new(path)))
        .transpose()?
        .unwrap_or_else(|| vec![0.0; 16000]);
    for device in [LocalDevice::Cpu, LocalDevice::DirectMl, LocalDevice::Auto] {
        engine.unload();
        let started = std::time::Instant::now();
        match engine.transcribe_samples_with_language(&samples, device, language) {
            Ok(text) => println!(
                "{device:?}: provider={:?}, load+inference={:?}, result={text:?}",
                engine.execution_provider(),
                started.elapsed()
            ),
            Err(error) => println!("{device:?}: unavailable: {error}"),
        }
    }
    engine.unload();
    anyhow::ensure!(
        engine.execution_provider().is_none(),
        "Unloading did not release the model"
    );
    Ok(())
}

/// Headerless signed 16-bit little-endian PCM, mono 16 kHz.
fn read_pcm(path: &Path) -> anyhow::Result<Vec<f32>> {
    anyhow::ensure!(
        std::fs::metadata(path)?.len() <= 10 * 1024 * 1024,
        "Fixture exceeds 10 MiB: {}",
        path.display()
    );
    let bytes = std::fs::read(path)?;
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len() % 2 == 0,
        "Invalid PCM16 fixture: {}",
        path.display()
    );
    Ok(bytes
        .chunks_exact(2)
        .map(|p| i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.0)
        .collect())
}
