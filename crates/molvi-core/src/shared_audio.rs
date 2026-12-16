//! Consumer state for one native stream. Runs off the real-time callback.
use crate::audio::{AudioRecorder, TARGET_SAMPLE_RATE};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};

pub(crate) type Reply<T> = mpsc::Sender<Result<T, String>>;
pub(crate) enum Command {
    Begin(bool, Reply<()>),
    End(Reply<Vec<f32>>),
    Subscribe(
        u64,
        bool,
        mpsc::SyncSender<Vec<f32>>,
        Arc<AtomicBool>,
        Reply<()>,
    ),
    Unsubscribe(u64),
    Rewind(usize, Reply<()>),
    Snapshot(usize, Reply<Vec<f32>>),
}

/// Linear interpolation with an integer phase, independent of packet boundaries.
pub(crate) struct Resampler {
    rate: u32,
    seen: u64,
    next: u64,
    previous: f32,
}
impl Resampler {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            rate,
            seen: 0,
            next: 0,
            previous: 0.0,
        }
    }
    pub(crate) fn push(&mut self, input: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        for &sample in input {
            let position = self.seen * TARGET_SAMPLE_RATE as u64;
            while self.next <= position {
                let distance = position - self.next;
                let fraction = distance as f32 / TARGET_SAMPLE_RATE as f32;
                out.push(sample * (1.0 - fraction) + self.previous * fraction);
                self.next += self.rate as u64;
            }
            self.previous = sample;
            self.seen += 1;
        }
        out
    }
}

type Subscriber = (mpsc::SyncSender<Vec<f32>>, Arc<AtomicBool>, bool);
pub(crate) struct SharedAudio {
    rate: u32,
    resampler: Resampler,
    recording: Option<Vec<f32>>,
    record_error: Option<String>,
    error: Option<String>,
    recent: VecDeque<f32>,
    rewind: VecDeque<f32>,
    capacity: usize,
    subscribers: BTreeMap<u64, Subscriber>,
}
impl SharedAudio {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            rate,
            resampler: Resampler::new(rate),
            recording: None,
            record_error: None,
            error: None,
            recent: VecDeque::new(),
            rewind: VecDeque::new(),
            capacity: 0,
            subscribers: BTreeMap::new(),
        }
    }
    pub(crate) fn fail(&mut self) {
        self.error = Some("Аудиоустройство потеряло данные. Выключите и включите захват.".into());
        self.recent.clear();
        self.rewind.clear();
        for (_, failed, _) in self.subscribers.values() {
            failed.store(true, Ordering::Release);
        }
        self.subscribers.clear();
    }
    pub(crate) fn push(&mut self, samples: &[f32]) {
        if self.error.is_some() {
            return;
        }
        if let Some(recording) = &mut self.recording {
            if recording.len() + samples.len() > self.rate as usize * 30 * 60 {
                self.record_error = Some("Запись достигла лимита 30 минут".into());
            } else if self.record_error.is_none() {
                recording.extend_from_slice(samples);
            }
        }
        // Only while a live consumer already holds the stream.
        if self.recording.is_none() && self.subscribers.values().any(|v| v.2) {
            let limit = self.rate as usize * 3 / 10;
            let tail = &samples[samples.len().saturating_sub(limit)..];
            self.recent
                .drain(..(self.recent.len() + tail.len()).saturating_sub(limit));
            self.recent.extend(tail);
        }
        if self.capacity > 0 {
            for &sample in samples {
                if self.rewind.len() == self.capacity {
                    self.rewind.pop_front();
                }
                self.rewind.push_back(sample);
            }
        }
        // Keep the phase even with no subscribers; joining never changes the foreground stream.
        let frame = self.resampler.push(samples);
        if !frame.is_empty() {
            self.subscribers
                .retain(|_, (tx, failed, _)| match tx.try_send(frame.clone()) {
                    Ok(()) => true,
                    Err(_) => {
                        failed.store(true, Ordering::Release);
                        false
                    }
                });
        }
    }
    pub(crate) fn command(&mut self, command: Command) {
        match command {
            Command::Begin(pre, reply) => {
                let result = if let Some(error) = &self.error {
                    Err(error.clone())
                } else if self.recording.is_some() {
                    Err("Уже идёт запись".into())
                } else {
                    self.recording = Some(if pre && self.subscribers.values().any(|v| v.2) {
                        self.recent.drain(..).collect()
                    } else {
                        Vec::new()
                    });
                    self.recent.clear();
                    self.record_error = None;
                    Ok(())
                };
                let _ = reply.send(result);
            }
            Command::End(reply) => {
                let samples = self.recording.take();
                let result = if let Some(error) = self.error.as_ref().or(self.record_error.as_ref())
                {
                    Err(error.clone())
                } else {
                    samples
                        .map(|s| AudioRecorder::resample_linear(&s, self.rate, TARGET_SAMPLE_RATE))
                        .ok_or_else(|| "Нет активной записи".into())
                };
                let _ = reply.send(result);
            }
            Command::Subscribe(id, pre, tx, failed, reply) => {
                let result = if let Some(error) = &self.error {
                    Err(error.clone())
                } else {
                    self.subscribers.insert(id, (tx, failed, pre));
                    Ok(())
                };
                let _ = reply.send(result);
            }
            Command::Unsubscribe(id) => {
                self.subscribers.remove(&id);
                if !self.subscribers.values().any(|v| v.2) {
                    self.recent.clear()
                }
            }
            Command::Rewind(seconds, reply) => {
                self.capacity = seconds.min(120) * self.rate as usize;
                if self.capacity == 0 {
                    self.rewind = VecDeque::new();
                }
                while self.rewind.len() > self.capacity {
                    self.rewind.pop_front();
                }
                let _ = reply.send(self.error.clone().map_or(Ok(()), Err));
            }
            Command::Snapshot(seconds, reply) => {
                let result = if let Some(error) = &self.error {
                    Err(error.clone())
                } else if self.capacity == 0 {
                    Err("Audio Rewind выключен".into())
                } else {
                    let count = seconds.min(120) * self.rate as usize;
                    let raw: Vec<_> = self
                        .rewind
                        .iter()
                        .skip(self.rewind.len().saturating_sub(count))
                        .copied()
                        .collect();
                    Ok(AudioRecorder::resample_linear(
                        &raw,
                        self.rate,
                        TARGET_SAMPLE_RATE,
                    ))
                };
                let _ = reply.send(result);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resampling_does_not_depend_on_packet_boundaries() {
        for rate in [16000, 44100, 48000, 8000] {
            let input: Vec<_> = (0..10001).map(|i| (i as f32 * 0.03).sin()).collect();
            let whole = Resampler::new(rate).push(&input);
            let mut stream = Resampler::new(rate);
            let pieces: Vec<_> = input
                .chunks(137)
                .flat_map(|part| stream.push(part))
                .collect();
            assert_eq!(whole, pieces);
        }
    }
    #[test]
    fn context_is_bounded_and_only_added_on_request() {
        let mut s = SharedAudio::new(16000);
        let (tx, _rx) = mpsc::sync_channel(5);
        s.command(Command::Subscribe(
            1,
            true,
            tx,
            Arc::new(AtomicBool::new(false)),
            mpsc::channel().0,
        ));
        for pre in [false, true] {
            s.push(&vec![0.1; 16000]);
            s.command(Command::Begin(pre, mpsc::channel().0));
            assert_eq!(
                s.recording.as_ref().unwrap().len(),
                if pre { 4800 } else { 0 }
            );
            s.command(Command::End(mpsc::channel().0));
        }
    }
    #[test]
    fn slow_subscriber_does_not_damage_recording_or_rewind() {
        let mut state = SharedAudio::new(16000);
        let (tx, _rx) = mpsc::sync_channel(1);
        let failed = Arc::new(AtomicBool::new(false));
        let (reply, ready) = mpsc::channel();
        state.command(Command::Subscribe(1, false, tx, failed.clone(), reply));
        ready.recv().unwrap().unwrap();
        let (reply, _) = mpsc::channel();
        state.command(Command::Begin(false, reply));
        let (reply, _) = mpsc::channel();
        state.command(Command::Rewind(1, reply));
        state.push(&vec![0.1; 16000]);
        state.push(&vec![0.2; 16000]);
        assert!(failed.load(Ordering::Acquire));
        let (reply, result) = mpsc::channel();
        state.command(Command::End(reply));
        assert_eq!(result.recv().unwrap().unwrap().len(), 32000);
        let (reply, result) = mpsc::channel();
        state.command(Command::Snapshot(120, reply));
        assert_eq!(result.recv().unwrap().unwrap(), vec![0.2; 16000]);
        let (reply, _) = mpsc::channel();
        state.command(Command::Rewind(0, reply));
        assert!(state.rewind.is_empty());
        assert_eq!(state.rewind.capacity(), 0);
    }
    #[test]
    fn capture_loss_invalidates_both_consumers_and_buffer() {
        let mut state = SharedAudio::new(16000);
        let (reply, _) = mpsc::channel();
        state.command(Command::Begin(false, reply));
        let (reply, _) = mpsc::channel();
        state.command(Command::Rewind(30, reply));
        state.push(&[0.5; 100]);
        state.fail();
        let (reply, result) = mpsc::channel();
        state.command(Command::Snapshot(30, reply));
        assert!(result.recv().unwrap().is_err());
        let (reply, result) = mpsc::channel();
        state.command(Command::End(reply));
        assert!(result.recv().unwrap().is_err());
    }
}
