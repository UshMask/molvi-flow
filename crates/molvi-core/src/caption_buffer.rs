//! Bounded mono 16 kHz caption segments, independent of capture packet sizes.
pub struct CaptionBuffer {
    samples: Vec<f32>,
    target: usize,
}

/// Split at a natural pause when possible. This is only an energy gate,
/// not speech detection: recognizers can still return NoSpeech for music.
pub struct SpeechSegments {
    buffer: CaptionBuffer,
    partial: Vec<f32>,
    quiet: usize,
    voiced: bool,
}

impl SpeechSegments {
    const FRAME: usize = 320; // 20 ms
    const PAUSE: usize = 20; // 400 ms
    const MIN: usize = 16_000; // avoid many tiny recognizer calls

    pub fn new(max_seconds: usize) -> Self {
        Self {
            buffer: CaptionBuffer::new(max_seconds),
            partial: Vec::with_capacity(Self::FRAME),
            quiet: 0,
            voiced: false,
        }
    }

    pub fn push(&mut self, mut packet: &[f32]) -> Vec<Vec<f32>> {
        let mut output = Vec::new();
        while !packet.is_empty() {
            let n = packet.len().min(Self::FRAME - self.partial.len());
            self.partial.extend_from_slice(&packet[..n]);
            packet = &packet[n..];
            if self.partial.len() < Self::FRAME {
                break;
            }
            if Self::audible(&self.partial) {
                self.voiced = true;
                self.quiet = 0;
            } else {
                self.quiet += 1;
            }
            let complete = self.buffer.push(&self.partial);
            self.partial.clear();
            if let Some(full) = complete {
                if self.voiced {
                    output.push(full);
                }
                self.reset();
            } else if self.quiet >= Self::PAUSE && self.buffer.samples.len() >= Self::MIN {
                if let Some(phrase) = self.finish() {
                    output.push(phrase);
                }
            }
        }
        output
    }

    /// Also used when WASAPI stops delivering packets during silence.
    pub fn finish(&mut self) -> Option<Vec<f32>> {
        let voiced = self.voiced || Self::audible(&self.partial);
        self.buffer.samples.append(&mut self.partial);
        self.reset();
        let samples = std::mem::take(&mut self.buffer.samples);
        voiced.then_some(samples)
    }

    fn reset(&mut self) {
        self.voiced = false;
        self.quiet = 0;
    }

    fn audible(samples: &[f32]) -> bool {
        samples.iter().map(|x| x * x).sum::<f32>() > 0.00001 * samples.len() as f32
    }
}
impl CaptionBuffer {
    pub fn new(seconds: usize) -> Self {
        Self {
            samples: Vec::new(),
            target: seconds.clamp(2, 10) * 16000,
        }
    }
    pub fn push(&mut self, frame: &[f32]) -> Option<Vec<f32>> {
        self.samples.extend_from_slice(frame);
        if self.samples.len() < self.target {
            return None;
        }
        let tail = self.samples.split_off(self.target);
        let completed = std::mem::replace(&mut self.samples, tail);
        if self.samples.len() > self.target {
            self.samples.drain(..self.samples.len() - self.target);
        }
        Some(completed)
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn pauses_and_final_partial_speech_are_packet_independent() {
        let mut audio = vec![0.1; 16_000];
        audio.extend(vec![0.; 6_400]);
        audio.extend(vec![0.2; 7_017]);
        for size in [127, 320, 2_813, audio.len()] {
            let mut gate = super::SpeechSegments::new(4);
            let segments: Vec<_> = audio.chunks(size).flat_map(|p| gate.push(p)).collect();
            assert_eq!(segments, vec![&audio[..22_400]]);
            assert_eq!(gate.finish().unwrap(), &audio[22_400..]);
            assert!(gate.finish().is_none());
        }
    }

    #[test]
    fn long_silence_is_skipped_and_continuous_speech_is_bounded() {
        let mut gate = super::SpeechSegments::new(4);
        for _ in 0..600 {
            assert!(gate.push(&[0.0; 3200]).is_empty());
        }
        assert!(gate.finish().is_none());
        let groups = gate.push(&vec![0.1; 128_000]);
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().all(|g| g.len() == 64_000));
        assert!(gate.finish().is_none());
    }

    #[test]
    fn boundaries_are_independent_of_packets_and_memory_is_bounded() {
        let mut buffer = super::CaptionBuffer::new(2);
        let mut count = 0;
        for _ in 0..64 {
            if let Some(segment) = buffer.push(&vec![0.1; 1000]) {
                assert_eq!(segment.len(), 32000);
                count += 1;
            }
        }
        assert_eq!(count, 2);
        buffer.push(&vec![0.0; 200000]);
        assert!(buffer.samples.len() <= 32000);
    }
}
