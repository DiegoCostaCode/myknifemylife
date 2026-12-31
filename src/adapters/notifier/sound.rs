use anyhow::Result;
use async_trait::async_trait;
use std::f64::consts::PI;
use tracing::debug;

use crate::domain::knife::{BuyOrderOpportunity, KnifeDeal};
use crate::ports::notifier::Notifier;

/// Subtle glass-bell "plim" notifier (two-note C6 -> G6 gentle chime, synthesized in memory).
pub struct SoundNotifier {
    volume: f64,
}

impl SoundNotifier {
    pub fn new(volume: f64) -> Self {
        Self {
            volume: volume.clamp(0.05, 1.0),
        }
    }

    /// Plays the subtle "plim" chime asynchronously without blocking the Tokio runtime.
    pub async fn play_plim(&self) -> Result<()> {
        let wav = synthesize_plim_wav(self.volume);
        tokio::task::spawn_blocking(move || play_wav_memory(&wav)).await??;
        Ok(())
    }
}

#[async_trait]
impl Notifier for SoundNotifier {
    fn name(&self) -> &'static str {
        "sound-plim"
    }

    async fn notify_deal(&self, deal: &KnifeDeal) -> Result<()> {
        debug!(listing_id = %deal.listing_id, "Playing subtle plim sound alert");
        self.play_plim().await
    }

    async fn notify_buy_order(&self, opp: &BuyOrderOpportunity) -> Result<()> {
        debug!(skin = %opp.market_hash_name, "Playing subtle plim sound alert for Buy Order");
        self.play_plim().await
    }
}

/// Synthesizes a subtle, warm 460ms "plim" chime (16-bit PCM mono WAV at 44.1 kHz):
/// - Soft C6 (1046.5 Hz) at t=0ms + gentle G6 (1568.0 Hz) at t=75ms (perfect fifth interval).
/// - 8ms smooth fade-in (zero click/pop) and smooth exponential bell decay.
pub fn synthesize_plim_wav(volume: f64) -> Vec<u8> {
    const SAMPLE_RATE: u32 = 44_100;
    const DURATION_SECS: f64 = 0.46;
    let num_samples = (SAMPLE_RATE as f64 * DURATION_SECS) as usize;
    let data_size = (num_samples * 2) as u32; // 16-bit mono = 2 bytes/sample
    let file_size = 36 + data_size;

    let mut buf = Vec::with_capacity((44 + data_size) as usize);

    // RIFF WAV header
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&file_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = 1 (PCM)
    buf.extend_from_slice(&1u16.to_le_bytes()); // NumChannels = 1 (Mono)
    buf.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    buf.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // ByteRate
    buf.extend_from_slice(&2u16.to_le_bytes()); // BlockAlign
    buf.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_size.to_le_bytes());

    let gain = volume.clamp(0.05, 1.0);

    for i in 0..num_samples {
        let t = i as f64 / SAMPLE_RATE as f64;
        let mut sample = 0.0;

        // Note 1: C6 (1046.50 Hz) + soft 2nd harmonic
        sample += bell_note(t, 0.0, 1046.50, 10.5) * 0.55;
        // Note 2: G6 (1567.98 Hz) entering 75ms later for a clean subtle "plim"
        sample += bell_note(t, 0.075, 1567.98, 9.5) * 0.65;

        // Soft global tail fade-out on the last 30ms to guarantee zero click at end
        let tail_env = if t > DURATION_SECS - 0.03 {
            ((DURATION_SECS - t) / 0.03).clamp(0.0, 1.0)
        } else {
            1.0
        };

        let clamped = (sample * gain * tail_env).clamp(-1.0, 1.0);
        let pcm = (clamped * i16::MAX as f64) as i16;
        buf.extend_from_slice(&pcm.to_le_bytes());
    }

    buf
}

fn bell_note(t: f64, start: f64, freq_hz: f64, decay: f64) -> f64 {
    if t < start {
        return 0.0;
    }
    let dt = t - start;
    // Smooth 8ms cosine attack avoids any harsh percussive click
    let attack = if dt < 0.008 {
        0.5 * (1.0 - (PI * dt / 0.008).cos())
    } else {
        1.0
    };
    let env = attack * (-decay * dt).exp();
    let fundamental = (2.0 * PI * freq_hz * dt).sin();
    let harmonic = (2.0 * PI * (freq_hz * 2.0) * dt).sin() * 0.22 * (-decay * 1.6 * dt).exp();
    env * (fundamental + harmonic)
}

#[cfg(windows)]
fn play_wav_memory(wav: &[u8]) -> Result<()> {
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn PlaySoundW(psz_sound: *const u8, hmod: isize, fdw_sound: u32) -> i32;
    }

    const SND_SYNC: u32 = 0x0000;
    const SND_NODEFAULT: u32 = 0x0002;
    const SND_MEMORY: u32 = 0x0004;

    // SAFETY: `wav` is a valid in-memory RIFF/WAV buffer that lives for the entire synchronous call.
    let ok = unsafe { PlaySoundW(wav.as_ptr(), 0, SND_MEMORY | SND_NODEFAULT | SND_SYNC) };
    if ok == 0 {
        anyhow::bail!("Windows PlaySoundW failed to play subtle chime");
    }
    Ok(())
}

#[cfg(not(windows))]
fn play_wav_memory(_wav: &[u8]) -> Result<()> {
    // Headless Linux/Docker environments gracefully skip local speaker playback.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::synthesize_plim_wav;

    #[test]
    fn synthesizes_valid_riff_wave_buffer() {
        let wav = synthesize_plim_wav(0.22);
        assert!(wav.len() > 44);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
    }
}
