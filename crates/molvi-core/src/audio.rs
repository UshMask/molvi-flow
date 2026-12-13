//! Capture streams stay on their owner thread. The callback only downmixes into a bounded SPSC queue.
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream};
use ringbuf::{
    traits::{Consumer, Producer, Split},
    HeapProd, HeapRb,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

pub const TARGET_SAMPLE_RATE: u32 = 16000;

/// Ignore a muted or stuck PCM stream. This deliberately accepts very quiet
/// changing signals; deciding whether those contain speech belongs to the ASR.
pub fn has_audio_signal(samples: &[f32]) -> bool {
    let mut low = f32::INFINITY;
    let mut high = f32::NEG_INFINITY;
    samples.iter().copied().filter(|v| v.is_finite()).any(|v| {
        low = low.min(v);
        high = high.max(v);
        high - low > 2.0 / 32768.0
    })
}
const DRIVER_TIMEOUT: Duration = Duration::from_secs(10);
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSource {
    Microphone,
    SystemLoopback,
}

#[derive(Clone, Default)]
pub struct AudioLevelState {
    level: Arc<AtomicU32>,
    device: Arc<std::sync::Mutex<String>>,
    signal_peak: Arc<AtomicU32>,
}
impl AudioLevelState {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn device_name(&self) -> String {
        self.device
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// Peak of varying audio since the previous read, excluding stuck streams.
    pub fn take_signal_peak(&self) -> f32 {
        f32::from_bits(self.signal_peak.swap(0, Ordering::Relaxed))
    }
    fn observe(&self, samples: &[f32]) {
        let rms = (samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32).sqrt();
        let value = if rms.is_finite() {
            (rms * 5.0).min(1.0)
        } else {
            0.0
        };
        self.set(value);
        if has_audio_signal(samples) {
            self.signal_peak
                .fetch_max(value.to_bits(), Ordering::Relaxed);
        }
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
    pub fn set(&self, val: f32) {
        self.level.store(val.to_bits(), Ordering::Relaxed);
    }
}

enum Command {
    Shared(crate::shared_audio::Command),
    Snapshot(usize, mpsc::Sender<Vec<f32>>),
    Stop(mpsc::Sender<Result<Vec<f32>, String>>),
}

pub struct AudioRecorder {
    source: AudioSource,
    level_state: AudioLevelState,
    commands: Option<mpsc::Sender<Command>>,
    worker: Option<std::thread::JoinHandle<()>>,
    running: Arc<AtomicBool>,
    rolling_seconds: Option<usize>,
    shared: bool,
}
impl AudioRecorder {
    pub fn new(level: AudioLevelState) -> Result<Self> {
        Self::new_with_source(level, AudioSource::Microphone)
    }
    pub fn new_with_source(level_state: AudioLevelState, source: AudioSource) -> Result<Self> {
        Ok(Self {
            source,
            level_state,
            commands: None,
            worker: None,
            running: Arc::new(AtomicBool::new(false)),
            rolling_seconds: None,
            shared: false,
        })
    }
    pub fn start(&mut self) -> Result<()> {
        if self.is_recording() {
            return Ok(());
        }
        if self.worker.is_some() {
            let _ = self.stop();
        }
        let (commands, rx) = mpsc::channel();
        let (ready, ready_rx) = mpsc::sync_channel(1);
        let source = self.source;
        let level = self.level_state.clone();
        // A driver may finish an old timed-out initialization after a retry starts.
        // Give each worker its own flag so its shutdown cannot stop the new epoch.
        self.running = Arc::new(AtomicBool::new(false));
        let running = self.running.clone();
        let rolling = self.rolling_seconds;
        let shared = self.shared;
        self.worker = Some(
            std::thread::Builder::new()
                .name("molvi-audio".into())
                .spawn(move || {
                    let outcome = capture(source, rolling, shared, &level, &running, rx, &ready);
                    if let Err(error) = outcome {
                        let _ = ready.send(Err(error.to_string()));
                    }
                    running.store(false, Ordering::Release);
                    level.set(0.0);
                })?,
        );
        self.commands = Some(commands);
        let error = match ready_rx.recv_timeout(DRIVER_TIMEOUT) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => anyhow!("Не удалось открыть аудиоустройство: {error}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                anyhow!(
                    "Аудиоустройство не ответило за {} с. Повторите запись.",
                    DRIVER_TIMEOUT.as_secs()
                )
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                anyhow!("Поток аудио остановился до начала записи")
            }
        };
        // Dropping the sender makes a late initialization exit without retaining a stream.
        self.commands.take();
        self.worker.take();
        Err(error)
    }
    pub(crate) fn start_shared(&mut self) -> Result<()> {
        self.shared = true;
        self.start()
    }
    pub(crate) fn shared_command(&self, command: crate::shared_audio::Command) -> Result<()> {
        self.commands
            .as_ref()
            .ok_or_else(|| anyhow!("Поток аудио остановлен"))?
            .send(Command::Shared(command))
            .map_err(|_| anyhow!("Поток аудио остановлен"))
    }
    pub(crate) fn shared_request<T>(
        &self,
        make: impl FnOnce(mpsc::Sender<Result<T, String>>) -> crate::shared_audio::Command,
    ) -> Result<T> {
        let (tx, rx) = mpsc::channel();
        self.shared_command(make(tx))?;
        rx.recv_timeout(Duration::from_secs(10))
            .map_err(|e| anyhow!("Аудиосервис: {e}"))?
            .map_err(|e| anyhow!(e))
    }
    pub fn stop(&mut self) -> Result<Vec<f32>> {
        self.stop_with_timeout(DRIVER_TIMEOUT)
    }
    fn stop_with_timeout(&mut self, timeout: Duration) -> Result<Vec<f32>> {
        let Some(commands) = self.commands.take() else {
            return Ok(Vec::new());
        };
        // Take ownership before waiting. A timed-out driver must not be joined
        // later from Drop when a caller is trying to recover from the timeout.
        let worker = self.worker.take();
        let (tx, rx) = mpsc::channel();
        commands
            .send(Command::Stop(tx))
            .map_err(|_| anyhow!("Поток аудиозахвата завершился"))?;
        let result = rx
            .recv_timeout(timeout)
            .map_err(|e| anyhow!("Остановка аудио: {e}"))?;
        if let Some(worker) = worker {
            let _ = worker.join();
        }
        result.map_err(|e| anyhow!(e))
    }
    pub fn is_recording(&self) -> bool {
        self.commands.is_some() && self.running.load(Ordering::Acquire)
    }
    pub fn audio_level(&self) -> f32 {
        self.level_state.get()
    }
    pub fn peek_recent_samples(&self, samples: usize) -> Vec<f32> {
        let Some(commands) = &self.commands else {
            return Vec::new();
        };
        let (tx, rx) = mpsc::channel();
        if commands.send(Command::Snapshot(samples, tx)).is_err() {
            return Vec::new();
        }
        rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default()
    }
    pub fn resample_linear(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
        if input.is_empty() {
            return Vec::new();
        }
        if from_rate == to_rate {
            return input.to_vec();
        }
        let ratio = from_rate as f64 / to_rate as f64;
        let out_len = (input.len() as f64 / ratio) as usize;
        let mut output = Vec::with_capacity(out_len);

        for i in 0..out_len {
            let src_idx = i as f64 * ratio;
            let idx0 = src_idx.floor() as usize;
            let idx1 = (idx0 + 1).min(input.len() - 1);
            let frac = (src_idx - idx0 as f64) as f32;

            let sample = input[idx0] * (1.0 - frac) + input[idx1] * frac;
            output.push(sample);
        }

        output
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut producer: HeapProd<f32>,
    overflow: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
) -> Result<Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    Ok(device.build_input_stream(
        config,
        move |data: &[T], _| {
            // No locks, allocations, logging, inference, database, or waits on this thread.
            for frame in data.chunks_exact(channels) {
                let sample =
                    frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32;
                if producer.try_push(sample).is_err() {
                    overflow.fetch_add(1, Ordering::Relaxed);
                }
            }
        },
        move |_| {
            failed.store(true, Ordering::Relaxed);
        },
        None,
    )?)
}

fn capture(
    source: AudioSource,
    rolling: Option<usize>,
    shared: bool,
    level: &AudioLevelState,
    running: &AtomicBool,
    commands: mpsc::Receiver<Command>,
    ready: &mpsc::SyncSender<Result<(), String>>,
) -> Result<()> {
    let host = cpal::default_host();
    let device = match source {
        AudioSource::Microphone => host.default_input_device(),
        AudioSource::SystemLoopback => host.default_output_device(),
    }
    .ok_or_else(|| anyhow!("Аудиоустройство не найдено"))?;
    let name = device.name().unwrap_or_default();
    let supported = match source {
        AudioSource::Microphone => device.default_input_config()?,
        AudioSource::SystemLoopback => device.default_output_config()?,
    };
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let rate = config.sample_rate.0;
    if config.channels == 0 || rate == 0 {
        return Err(anyhow!("Неверный формат устройства"));
    }
    let (producer, mut consumer) = HeapRb::<f32>::new(rate as usize * 2).split();
    let overflow = Arc::new(AtomicU64::new(0));
    let failed = Arc::new(AtomicBool::new(false));
    let stream = match format {
        SampleFormat::F32 => {
            build_stream::<f32>(&device, &config, producer, overflow.clone(), failed.clone())?
        }
        SampleFormat::I16 => {
            build_stream::<i16>(&device, &config, producer, overflow.clone(), failed.clone())?
        }
        SampleFormat::U16 => {
            build_stream::<u16>(&device, &config, producer, overflow.clone(), failed.clone())?
        }
        _ => return Err(anyhow!("Неподдерживаемый формат аудио: {format:?}")),
    };
    let mut stream = Some(stream);
    stream.as_ref().unwrap().play()?;
    *level.device.lock().unwrap_or_else(|e| e.into_inner()) = name;
    running.store(true, Ordering::Release);
    if ready.send(Ok(())).is_err() {
        return Ok(());
    }
    if shared {
        let mut state = crate::shared_audio::SharedAudio::new(rate);
        let mut chunk = [0.0; 2048];
        loop {
            if failed.load(Ordering::Relaxed) || overflow.load(Ordering::Relaxed) > 0 {
                state.fail();
            }
            loop {
                let count = consumer.pop_slice(&mut chunk);
                if count == 0 {
                    break;
                }
                level.observe(&chunk[..count]);
                state.push(&chunk[..count]);
            }
            match commands.recv_timeout(Duration::from_millis(5)) {
                Ok(Command::Shared(command)) => {
                    // Drain again at the command boundary: End includes the queued tail;
                    // Begin excludes audio that preceded this segment.
                    if failed.load(Ordering::Relaxed) || overflow.load(Ordering::Relaxed) > 0 {
                        state.fail();
                    }
                    loop {
                        let count = consumer.pop_slice(&mut chunk);
                        if count == 0 {
                            break;
                        }
                        state.push(&chunk[..count]);
                    }
                    state.command(command);
                }
                Ok(Command::Stop(reply)) => {
                    stream.take();
                    let _ = reply.send(Ok(Vec::new()));
                    return Ok(());
                }
                Ok(Command::Snapshot(_, reply)) => {
                    let _ = reply.send(Vec::new());
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
    let limit = rolling.unwrap_or(30 * 60).max(1) * rate as usize;
    let mut audio = VecDeque::with_capacity(rate as usize);
    let mut exceeded = false;
    let mut chunk = [0f32; 2048];
    loop {
        drain_samples(
            &mut consumer,
            &mut audio,
            &mut chunk,
            limit,
            rolling.is_some(),
            &mut exceeded,
            level,
        );
        match commands.recv_timeout(Duration::from_millis(5)) {
            Ok(Command::Shared(_)) => {}
            Ok(Command::Snapshot(count, tx)) => {
                let source_count =
                    (count as u64 * rate as u64 / TARGET_SAMPLE_RATE as u64) as usize;
                let raw: Vec<_> = audio
                    .iter()
                    .skip(audio.len().saturating_sub(source_count))
                    .copied()
                    .collect();
                let _ = tx.send(AudioRecorder::resample_linear(
                    &raw,
                    rate,
                    TARGET_SAMPLE_RATE,
                ));
            }
            Ok(Command::Stop(tx)) => {
                stream.take();
                // Final samples already queued before dropping the stream must also be consumed.
                drain_samples(
                    &mut consumer,
                    &mut audio,
                    &mut chunk,
                    limit,
                    rolling.is_some(),
                    &mut exceeded,
                    level,
                );
                let result = if failed.load(Ordering::Relaxed)
                    || overflow.load(Ordering::Relaxed) > 0
                    || exceeded
                {
                    Err(
                        "Аудиозахват потерял данные или достиг лимита 30 минут. Повторите запись."
                            .into(),
                    )
                } else {
                    Ok(AudioRecorder::resample_linear(
                        &audio.into_iter().collect::<Vec<_>>(),
                        rate,
                        TARGET_SAMPLE_RATE,
                    ))
                };
                let _ = tx.send(result);
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn drain_samples(
    consumer: &mut ringbuf::HeapCons<f32>,
    audio: &mut VecDeque<f32>,
    chunk: &mut [f32],
    limit: usize,
    rolling: bool,
    exceeded: &mut bool,
    level: &AudioLevelState,
) {
    loop {
        let count = consumer.pop_slice(chunk);
        if count == 0 {
            break;
        }
        let rms = (chunk[..count].iter().map(|v| v * v).sum::<f32>() / count as f32).sqrt();
        level.set((rms * 5.0).clamp(0.0, 1.0));
        for sample in &chunk[..count] {
            if audio.len() == limit {
                if rolling {
                    audio.pop_front();
                } else {
                    *exceeded = true;
                    continue;
                }
            }
            audio.push_back(*sample);
        }
    }
}

pub struct AudioRewindBuffer {
    recorder: AudioRecorder,
}
impl AudioRewindBuffer {
    pub fn new(seconds: usize) -> Result<Self> {
        let mut recorder =
            AudioRecorder::new_with_source(AudioLevelState::new(), AudioSource::SystemLoopback)?;
        recorder.rolling_seconds = Some(seconds.clamp(1, 300));
        Ok(Self { recorder })
    }
    pub fn start(&mut self) -> Result<()> {
        self.recorder.start()
    }
    pub fn stop(&mut self) {
        let _ = self.recorder.stop();
    }
    pub fn is_running(&self) -> bool {
        self.recorder.is_recording()
    }
    pub fn snapshot(&self, seconds: usize) -> Vec<f32> {
        self.recorder
            .peek_recent_samples(seconds.min(300) * TARGET_SAMPLE_RATE as usize)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muted_and_stuck_streams_are_distinct_from_quiet_audio() {
        assert!(!has_audio_signal(&[0.0; 512]));
        assert!(!has_audio_signal(&[0.25; 512]));
        assert!(!has_audio_signal(&[f32::NAN, f32::INFINITY]));
        assert!(has_audio_signal(&[0.0, 0.0001, 0.0]));
    }

    #[test]
    fn timed_out_stop_releases_the_worker_handle() {
        let mut recorder = AudioRecorder::new(AudioLevelState::new()).unwrap();
        let (commands, receiver) = mpsc::channel();
        let (release, driver) = mpsc::channel();
        recorder.commands = Some(commands);
        recorder.worker = Some(std::thread::spawn(move || {
            let _pending_stop = receiver.recv().unwrap();
            let _ = driver.recv();
        }));

        let result = recorder.stop_with_timeout(Duration::ZERO);
        release.send(()).unwrap();
        assert!(result.is_err());
        assert!(recorder.commands.is_none());
        assert!(recorder.worker.is_none());
    }

    #[test]
    fn test_resample_linear_identity() {
        let input = vec![0.1f32, 0.2, 0.3, 0.4];
        let resampled = AudioRecorder::resample_linear(&input, 16000, 16000);
        assert_eq!(input, resampled);
    }

    #[test]
    fn test_resample_linear_downsample() {
        // 48 kHz to 16 kHz (3:1 ratio)
        let input = vec![0.0f32; 480];
        let resampled = AudioRecorder::resample_linear(&input, 48000, 16000);
        assert_eq!(resampled.len(), 160);
    }

    #[test]
    fn diagnostics_ignore_muted_stuck_and_non_finite_audio() {
        let state = AudioLevelState::new();
        state.observe(&[0.1; 16]);
        state.observe(&[0., f32::NAN, 1.]);
        assert_eq!(state.take_signal_peak(), 0.);
        state.observe(&[0.1, -0.1]);
        state.observe(&[0.; 16]);
        assert!(state.take_signal_peak() > 0.4);
        assert_eq!(state.take_signal_peak(), 0.);
    }

    #[test]
    fn test_audio_level_state() {
        let state = AudioLevelState::new();
        assert_eq!(state.get(), 0.0);
        state.set(0.75);
        assert_eq!(state.get(), 0.75);
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    #[test]
    fn rolling_buffer_keeps_tail_and_recording_overflow_is_visible() {
        let (mut producer, mut consumer) = HeapRb::<f32>::new(8).split();
        for n in 0..8 {
            producer.try_push(n as f32).unwrap();
        }
        assert!(producer.try_push(9.0).is_err());
        let mut audio = VecDeque::new();
        let mut chunk = [0.0; 3];
        let mut overflow = false;
        drain_samples(
            &mut consumer,
            &mut audio,
            &mut chunk,
            4,
            true,
            &mut overflow,
            &AudioLevelState::new(),
        );
        assert_eq!(
            audio.into_iter().collect::<Vec<_>>(),
            vec![4.0, 5.0, 6.0, 7.0]
        );
        assert!(!overflow);
        for n in 0..8 {
            producer.try_push(n as f32).unwrap();
        }
        let mut audio = VecDeque::new();
        drain_samples(
            &mut consumer,
            &mut audio,
            &mut chunk,
            4,
            false,
            &mut overflow,
            &AudioLevelState::new(),
        );
        assert!(overflow);
        assert_eq!(audio.len(), 4);
    }
}
