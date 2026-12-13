//! Log-mel spectrogram frontend for local GigaAM STT.
//! Exact port of the reference v3_e2e_ctc preprocessor:
//! 16 kHz mono, n_fft=320, win=320, hop=160, center=false, periodic Hann,
//! power spectrum, HTK mel scale, no filter normalization, 64 mels,
//! then log(clamp(x, 1e-9, 1e9)).

use std::f64::consts::PI;
use std::sync::OnceLock;

pub const SAMPLE_RATE: usize = 16000;
pub const N_FFT: usize = 320;
pub const WIN_LENGTH: usize = 320;
pub const HOP_LENGTH: usize = 160;
pub const N_MELS: usize = 64;
pub const BINS: usize = N_FFT / 2 + 1; // 161

struct MelTables {
    window: Vec<f64>,
    cos_table: Vec<f64>, // BINS * N_FFT
    sin_table: Vec<f64>, // BINS * N_FFT
    fbank: Vec<f64>,     // N_MELS * BINS
}

static TABLES: OnceLock<MelTables> = OnceLock::new();

fn get_tables() -> &'static MelTables {
    TABLES.get_or_init(|| {
        // 1. Periodic Hann window (torch.hann_window default)
        let mut window = vec![0.0f64; WIN_LENGTH];
        for (i, value) in window.iter_mut().enumerate() {
            *value = 0.5 * (1.0 - (2.0 * PI * i as f64 / WIN_LENGTH as f64).cos());
        }

        // 2. DFT tables (flat heap allocation)
        let mut cos_table = vec![0.0f64; BINS * N_FFT];
        let mut sin_table = vec![0.0f64; BINS * N_FFT];
        for k in 0..BINS {
            for n in 0..N_FFT {
                let ang = 2.0 * PI * k as f64 * n as f64 / N_FFT as f64;
                cos_table[k * N_FFT + n] = ang.cos();
                sin_table[k * N_FFT + n] = ang.sin();
            }
        }

        // 3. Mel filterbank (HTK mel scale, f_min=0, f_max=sr/2)
        fn hz_to_mel(hz: f64) -> f64 {
            2595.0 * (1.0 + hz / 700.0).log10()
        }
        fn mel_to_hz(mel: f64) -> f64 {
            700.0 * (10.0_f64.powf(mel / 2595.0) - 1.0)
        }

        let f_max = SAMPLE_RATE as f64 / 2.0;
        let mut freqs = vec![0.0f64; BINS];
        for (k, value) in freqs.iter_mut().enumerate() {
            *value = f_max * k as f64 / (BINS - 1) as f64;
        }

        let mut mel_pts = vec![0.0f64; N_MELS + 2];
        let mel_max = hz_to_mel(f_max);
        for (i, value) in mel_pts.iter_mut().enumerate() {
            *value = mel_to_hz(mel_max * i as f64 / (N_MELS + 1) as f64);
        }

        let mut fbank = vec![0.0f64; N_MELS * BINS];
        for m in 0..N_MELS {
            let left = mel_pts[m];
            let center = mel_pts[m + 1];
            let right = mel_pts[m + 2];
            for k in 0..BINS {
                let up = (freqs[k] - left) / (center - left);
                let down = (right - freqs[k]) / (right - center);
                fbank[m * BINS + k] = 0.0_f64.max(up.min(down));
            }
        }

        MelTables {
            window,
            cos_table,
            sin_table,
            fbank,
        }
    })
}

pub struct MelFrontend;

impl MelFrontend {
    /// Number of frames produced for a given sample count (center=false)
    pub fn frame_count(sample_count: usize) -> usize {
        if sample_count < WIN_LENGTH {
            0
        } else {
            (sample_count - WIN_LENGTH) / HOP_LENGTH + 1
        }
    }

    /// Computes the [N_MELS x frames] flat float array of log-mel spectrogram features
    /// Layout: flat row-major [N_MELS, frames], i.e. index = m * frames + t
    pub fn compute(samples: &[f32]) -> (Vec<f32>, usize) {
        let frames = Self::frame_count(samples.len());
        if frames == 0 {
            return (Vec::new(), 0);
        }

        let tables = get_tables();
        let mut mel = vec![0.0f32; N_MELS * frames];
        let mut frame = vec![0.0f64; N_FFT];
        let mut power = vec![0.0f64; BINS];

        for t in 0..frames {
            let offset = t * HOP_LENGTH;
            for i in 0..N_FFT {
                frame[i] = (samples[offset + i] as f64) * tables.window[i];
            }

            for (k, bin) in power.iter_mut().enumerate() {
                let mut re = 0.0;
                let mut im = 0.0;
                let k_base = k * N_FFT;
                for (n, &sample) in frame.iter().enumerate() {
                    re += sample * tables.cos_table[k_base + n];
                    im -= sample * tables.sin_table[k_base + n];
                }
                *bin = re * re + im * im;
            }

            for m in 0..N_MELS {
                let mut sum = 0.0;
                let m_base = m * BINS;
                for (k, &bin) in power.iter().enumerate() {
                    sum += bin * tables.fbank[m_base + k];
                }
                let clamped = sum.clamp(1e-9, 1e9);
                mel[m * frames + t] = clamped.ln() as f32;
            }
        }

        (mel, frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mel_frontend_frame_count() {
        assert_eq!(MelFrontend::frame_count(100), 0);
        assert_eq!(MelFrontend::frame_count(320), 1);
        assert_eq!(MelFrontend::frame_count(480), 2);
        assert_eq!(MelFrontend::frame_count(16000), (16000 - 320) / 160 + 1); // 99 frames
    }

    #[test]
    fn test_mel_frontend_compute() {
        let samples = vec![0.1f32; 1600]; // 100 ms
        let (features, frames) = MelFrontend::compute(&samples);
        assert_eq!(frames, (1600 - 320) / 160 + 1); // 9 frames
        assert_eq!(features.len(), N_MELS * frames);
        for &val in &features {
            assert!(val.is_finite());
            assert!(val < 20.0);
            assert!(val > -30.0);
        }
    }
}
