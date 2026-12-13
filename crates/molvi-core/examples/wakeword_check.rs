//! Manual smoke test for the openWakeWord-based wake-word cascade.
//!
//! Usage:
//!   cargo run -p molvi-core --example wakeword_check -- path/to/clip.wav
//!   cargo run -p molvi-core --example wakeword_check -- --listen 8
//!
//! The first form replays a 16-bit PCM WAV file through the detector and prints every
//! WakeWordEvent (plus a PASS/FAIL summary). The second form opens the default microphone
//! through WakeWordListener for N seconds and prints live events.

use molvi_core::audio::AudioRecorder;
use molvi_core::wakeword::{
    WakeWordConfig, WakeWordDetector, WakeWordEvent, WakeWordListener, WAKE_WORD_SAMPLE_RATE,
};
use std::time::{Duration, Instant};

fn read_wav(path: &str) -> Result<(Vec<f32>, u32), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }

    let mut offset = 12usize;
    let mut channels = 1u16;
    let mut sample_rate = WAKE_WORD_SAMPLE_RATE;
    let mut bits = 16u16;
    let mut data: Option<&[u8]> = None;

    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let body = offset + 8;
        let end = (body + size).min(bytes.len());
        match id {
            b"fmt " => {
                if body + 16 > bytes.len() {
                    return Err("truncated fmt chunk".into());
                }
                channels = u16::from_le_bytes(bytes[body + 2..body + 4].try_into().unwrap());
                sample_rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().unwrap());
                bits = u16::from_le_bytes(bytes[body + 14..body + 16].try_into().unwrap());
            }
            b"data" => data = Some(&bytes[body..end]),
            _ => {}
        }
        offset = body + size + (size & 1);
    }

    let data = data.ok_or("WAV has no data chunk")?;
    if bits != 16 {
        return Err(format!("only 16-bit PCM is supported, got {bits} bit"));
    }
    let channels = channels.max(1) as usize;
    let samples: Vec<f32> = data
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
        .collect();

    let mono: Vec<f32> = if channels == 1 {
        samples
    } else {
        samples
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect()
    };

    let mono = if sample_rate != WAKE_WORD_SAMPLE_RATE {
        AudioRecorder::resample_linear(&mono, sample_rate, WAKE_WORD_SAMPLE_RATE)
    } else {
        mono
    };

    Ok((mono, sample_rate))
}

fn replay(path: &str, pad_ms: u64) {
    let (samples, source_rate) = match read_wav(path) {
        Ok(value) => value,
        Err(err) => {
            eprintln!("ERROR: {err}");
            std::process::exit(2);
        }
    };
    // Prepend silence to emulate a warmed-up idle ring (the real app buffers ~2 s of audio
    // before the user says the wake word).
    let mut samples = {
        let mut padded = vec![0.0f32; (pad_ms as usize * WAKE_WORD_SAMPLE_RATE as usize) / 1000];
        padded.extend_from_slice(&samples);
        padded
    };
    samples.extend(std::iter::empty::<f32>());
    println!(
        "audio: {:.2} s at {} Hz -> {} samples @ {} Hz (pad {} ms)",
        samples.len() as f32 / source_rate as f32,
        source_rate,
        samples.len(),
        WAKE_WORD_SAMPLE_RATE,
        pad_ms
    );

    let mut detector = match WakeWordDetector::new(WakeWordConfig::default()) {
        Ok(detector) => detector,
        Err(err) => {
            eprintln!("ERROR: cannot create the wake-word detector: {err}");
            std::process::exit(2);
        }
    };
    println!("status: {:?}", detector.status());

    let started = Instant::now();
    let mut detections = 0usize;
    for chunk in samples.chunks(1280) {
        for event in detector.process_samples(chunk) {
            match event {
                WakeWordEvent::WordDetected { keyword, score } => {
                    detections += 1;
                    println!(
                        "DETECTED '{keyword}' score={score:.4} at {:?}",
                        started.elapsed()
                    );
                }
                other => println!("event: {other:?} at {:?}", started.elapsed()),
            }
        }
    }

    if detections > 0 {
        println!("PASS: {detections} detection(s)");
    } else {
        println!("FAIL: no wake word detected");
        std::process::exit(1);
    }
}

fn listen(seconds: u64) {
    let (mut listener, events) = match WakeWordListener::start(WakeWordConfig::default()) {
        Ok(value) => value,
        Err(err) => {
            eprintln!("ERROR: cannot start the wake-word listener: {err}");
            std::process::exit(2);
        }
    };
    println!("listening for {seconds} s (say the wake word)...");
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut count = 0usize;
    while Instant::now() < deadline {
        match events.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => {
                println!("event: {event:?}");
                if matches!(event, WakeWordEvent::WordDetected { .. }) {
                    count += 1;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    listener.stop();
    println!("stopped (detections: {count})");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--listen") => {
            let seconds = args
                .get(2)
                .and_then(|value| value.parse().ok())
                .unwrap_or(8);
            listen(seconds);
        }
        Some("--pad-ms") => {
            let pad_ms = args
                .get(2)
                .and_then(|value| value.parse().ok())
                .unwrap_or(2000);
            match args.get(3) {
                Some(path) => replay(path, pad_ms),
                None => {
                    eprintln!("usage: wakeword_check --pad-ms <ms> <clip.wav>");
                    std::process::exit(2);
                }
            }
        }
        Some(path) => replay(path, 0),
        None => {
            eprintln!(
                "usage: wakeword_check <clip.wav> | --pad-ms <ms> <clip.wav> | --listen [seconds]"
            );
            std::process::exit(2);
        }
    }
}
