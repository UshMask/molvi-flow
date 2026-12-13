//! Diagnostic: enumerate input devices and check which ones can actually be opened.
//! Usage: cargo run -p molvi-core --example audio_probe

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::SampleFormat;
use std::io::Write;

fn note(msg: &str) {
    let mut err = std::io::stderr();
    let _ = writeln!(err, "{msg}");
    let _ = err.flush();
}

fn try_open(device: &cpal::Device) -> Result<String, String> {
    let config = device
        .default_input_config()
        .map_err(|e| format!("config: {e}"))?;
    let format = config.sample_format();
    let channels = config.channels();
    let rate = config.sample_rate().0;
    let stream_config: cpal::StreamConfig = config.into();
    let err_fn = |e| note(&format!("stream error: {e}"));
    let built = match format {
        SampleFormat::F32 => {
            device.build_input_stream(&stream_config, move |_: &[f32], _| {}, err_fn, None)
        }
        SampleFormat::I16 => {
            device.build_input_stream(&stream_config, move |_: &[i16], _| {}, err_fn, None)
        }
        SampleFormat::U16 => {
            device.build_input_stream(&stream_config, move |_: &[u16], _| {}, err_fn, None)
        }
        other => return Err(format!("unsupported sample format {other:?}")),
    };
    let stream = built.map_err(|e| format!("open: {e}"))?;
    stream.play().map_err(|e| format!("play: {e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(100));
    drop(stream);
    Ok(format!("{rate} Hz, {channels} ch, {format:?}"))
}

fn main() {
    let host = cpal::default_host();
    note(&format!(
        "default input device: {:?}",
        host.default_input_device().and_then(|d| d.name().ok())
    ));
    let devices: Vec<cpal::Device> = match host.input_devices() {
        Ok(iter) => iter.collect(),
        Err(err) => {
            note(&format!("cannot enumerate input devices: {err}"));
            return;
        }
    };
    note(&format!("input devices: {}", devices.len()));
    for (index, device) in devices.iter().enumerate() {
        let name = device.name().unwrap_or_else(|_| format!("device #{index}"));
        note(&format!("probe [{index}] {name} ..."));
        match try_open(device) {
            Ok(info) => note(&format!("OK   [{index}] {name} -> {info}")),
            Err(err) => note(&format!("FAIL [{index}] {name} -> {err}")),
        }
    }
    note("done");
}
