//! Opt-in native-device check. Saves aggregate counts only; no audio, text or network calls.
use anyhow::{ensure, Result};
use molvi_core::{capture::CaptureService, AudioLevelState, AudioSource};
use std::time::{Duration, Instant};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    ensure!(
        args.iter().any(|a| a == "--live"),
        "Pass --live to check microphone and system capture"
    );
    let result = check(args.iter().any(|a| a == "--tone"));
    let report = match &result {
        Ok(report) => report.clone(),
        Err(error) => format!("FAIL: {error:#}\n"),
    };
    println!("{report}");
    if let Some(index) = args.iter().position(|a| a == "--report") {
        std::fs::write(
            args.get(index + 1)
                .ok_or_else(|| anyhow::anyhow!("Missing report path"))?,
            report,
        )?;
    }
    result.map(|_| ())
}

fn check(play_tone: bool) -> Result<String> {
    let mic = CaptureService::new(AudioLevelState::new())?;
    let (subscription, ready) = mic.subscribe()?;
    ready.wait_blocking()?;
    // Exercise the same detector API used by desktop, when installed models are available.
    let mut detector = molvi_core::wakeword::WakeWordDetector::new(Default::default())
        .ok()
        .filter(|d| d.is_ready());
    // Model loading can exceed the bounded subscriber backlog: acquire a fresh subscription.
    drop(subscription);
    let (subscription, ready) = mic.subscribe()?;
    ready.wait_blocking()?;
    mic.set_rewind(1)?.wait_blocking()?;
    let (recording, ready) = mic.begin()?;
    ready.wait_blocking()?;
    let start = Instant::now();
    let mut frames = 0;
    let mut total = 0;
    while start.elapsed() < Duration::from_secs(2) {
        if let Some(frame) = subscription.recv_timeout(Duration::from_millis(100))? {
            total += frame.len();
            frames += 1;
            if let Some(detector) = &mut detector {
                let _ = detector.process_samples(&frame);
            }
        }
    }
    let samples = recording.stop()?.wait_blocking()?;
    ensure!(
        samples.len() >= 16000,
        "Foreground did not capture a second of microphone audio"
    );
    let tail = mic.snapshot(120)?.wait_blocking()?;
    ensure!(
        tail.len() == 16000,
        "Rewind exceeded or did not fill its one-second capacity: {}",
        tail.len()
    );
    ensure!(
        subscription.recv_timeout(Duration::from_secs(1))?.is_some(),
        "Subscriber stopped with foreground"
    );
    drop(subscription);
    mic.set_rewind(0)?.wait_blocking()?;
    ensure!(
        mic.snapshot(1)?.wait_blocking().is_err(),
        "Disabled Rewind returned audio"
    );
    let (retry, ready) = mic.begin()?;
    ready.wait_blocking()?;
    std::thread::sleep(Duration::from_millis(300));
    ensure!(
        !retry.stop()?.wait_blocking()?.is_empty(),
        "Microphone did not reopen"
    );
    let mut report = format!("PASS microphone: foreground={} samples, subscriber={} frames/{} samples, rewind={} samples, detector={}, stopped/reopened\n", samples.len(), frames, total, tail.len(), detector.is_some());

    let system =
        CaptureService::new_with_source(AudioLevelState::new(), AudioSource::SystemLoopback)?;
    system.set_rewind(2)?.wait_blocking()?;
    let tone = if play_tone { Some(tone()?) } else { None };
    // Playback is optional: silent devices may provide zero frames, which is reported honestly.
    std::thread::sleep(Duration::from_secs(2));
    let samples = system.snapshot(120)?.wait_blocking()?;
    drop(tone);
    let peak = samples
        .iter()
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    if play_tone {
        ensure!(
            samples.len() >= 16000 && peak > 0.001,
            "Loopback did not capture the test tone"
        );
    }
    ensure!(
        samples.len() <= 32000,
        "System Rewind exceeded its capacity"
    );
    system.set_rewind(0)?.wait_blocking()?;
    ensure!(
        system.snapshot(2)?.wait_blocking().is_err(),
        "System Rewind retained disabled audio"
    );
    report.push_str(&format!(
        "PASS system loopback: {} samples in bounded RAM buffer, peak={peak:.5}, tone={play_tone}, disabled/cleared\n",
        samples.len()
    ));
    Ok(report)
}

fn tone() -> Result<cpal::Stream> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let device = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("No output device"))?;
    let supported = device.default_output_config()?;
    ensure!(
        supported.sample_format() == cpal::SampleFormat::F32,
        "Tone check requires f32 playback"
    );
    let config: cpal::StreamConfig = supported.into();
    let channels = config.channels as usize;
    let rate = config.sample_rate.0 as f32;
    let mut phase = 0.0_f32;
    let stream = device.build_output_stream(
        &config,
        move |data: &mut [f32], _| {
            for frame in data.chunks_mut(channels) {
                frame.fill(phase.sin() * 0.03);
                phase = (phase + 440.0 * std::f32::consts::TAU / rate) % std::f32::consts::TAU;
            }
        },
        |_| {},
        None,
    )?;
    stream.play()?;
    Ok(stream)
}
