use crate::config::Config;

pub fn frame_rms(frame_bytes: &[u8]) -> f64 {
    if frame_bytes.len() < 2 {
        return 0.0;
    }
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    for chunk in frame_bytes.chunks_exact(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f64;
        sum_sq += sample * sample;
        count += 1;
    }
    (sum_sq / count as f64).sqrt()
}

pub fn detect_smart_offset(pcm: &[u8], rate: u32, width: u16, channels: u16, cfg: &Config) -> usize {
    let bytes_per_ms = (rate as usize * width as usize * channels as usize) / 1000;
    if bytes_per_ms == 0 || width != 2 {
        return pcm.len().min(cfg.fallback_trim_ms * bytes_per_ms);
    }

    let frame_ms = 20usize;
    let frame_bytes = frame_ms * bytes_per_ms;
    let min_byte = pcm.len().min(cfg.min_trim_ms * bytes_per_ms);
    let max_byte = pcm.len().min(cfg.max_trim_ms * bytes_per_ms);

    let mut pos = min_byte;
    let mut silent_frames = 0usize;
    let mut saw_pause = false;

    while pos + frame_bytes <= max_byte {
        let rms = frame_rms(&pcm[pos..pos + frame_bytes]);
        if rms < cfg.silence_rms_threshold {
            silent_frames += 1;
            if silent_frames >= 3 {
                saw_pause = true;
            }
        } else if saw_pause {
            let lead_in = 3 * frame_bytes;
            return pos.saturating_sub(lead_in);
        } else {
            silent_frames = 0;
        }
        pos += frame_bytes;
    }

    pcm.len().min(cfg.fallback_trim_ms * bytes_per_ms)
}

pub fn generate_triangle_pcm(rate: u32, width: u16, channels: u16, cfg: &Config) -> Vec<u8> {
    if width != 2 {
        return Vec::new();
    }
    let total_sec = (cfg.triangle_duration_ms as f64 / 1000.0).max(0.2);
    // Relative timing scaled to total duration (reference pacing calibrated to 1.5s)
    let scale = total_sec / 1.50;
    let strikes: &[(f64, f64, f64)] = &[
        (0.00 * scale, 0.25 * scale, 0.70), // Strike 1
        (0.18 * scale, 0.25 * scale, 0.75), // Strike 2
        (0.36 * scale, 1.14 * scale, 1.00), // Strike 3 (lingering sustain)
    ];
    let base_freq = cfg.triangle_base_freq;
    // Inharmonic steel bar partials: (ratio, relative amplitude, base decay rate)
    let decay_scale = scale.max(0.1);
    let partials: &[(f64, f64, f64)] = &[
        (1.000, 0.55, 3.2 / decay_scale),
        (2.756, 0.35, 5.5 / decay_scale),
        (5.404, 0.20, 9.0 / decay_scale),
        (8.933, 0.10, 14.0 / decay_scale),
    ];
    let total_samples = (rate as f64 * total_sec) as usize;
    let mut out = Vec::with_capacity(total_samples * 2 * channels as usize);

    let max_amp = 30000.0 * (cfg.triangle_volume as f64 / 100.0).clamp(0.0, 1.0);

    for i in 0..total_samples {
        let t = i as f64 / rate as f64;
        let mut mix = 0.0f64;
        let shimmer = 0.88 + 0.12 * (2.0 * std::f64::consts::PI * 16.0 * t).sin();

        for &(start, dur, gain) in strikes {
            if t >= start && t <= start + dur {
                let dt = t - start;
                let attack = (dt / 0.0015).min(1.0);
                let release = if dt > dur - 0.03 {
                    ((dur - dt) / 0.03).max(0.0)
                } else {
                    1.0
                };
                let mut strike_sum = 0.0f64;
                for &(ratio, amp, decay) in partials {
                    let freq = base_freq * ratio;
                    if freq < (rate as f64 * 0.45) {
                        strike_sum += amp
                            * (-dt * decay).exp()
                            * (2.0 * std::f64::consts::PI * freq * dt).sin();
                    }
                }
                mix += gain * attack * release * strike_sum;
            }
        }
        let sample = ((mix * shimmer).clamp(-1.0, 1.0) * max_amp) as i16;
        let bytes = sample.to_le_bytes();
        for _ in 0..channels {
            out.extend_from_slice(&bytes);
        }
    }
    out
}

pub fn create_wav_header(data_len: u32, rate: u32, width: u16, channels: u16) -> [u8; 44] {
    let byte_rate = rate * width as u32 * channels as u32;
    let block_align = width * channels;
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&(36 + data_len).to_le_bytes());
    hdr[8..16].copy_from_slice(b"WAVEfmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&(width * 8).to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_len.to_le_bytes());
    hdr
}

pub fn render_wav(
    voice_pcm: &[u8],
    rate: u32,
    width: u16,
    channels: u16,
    prepend_chime: bool,
    cfg: &Config,
) -> Vec<u8> {
    let chime_pcm = if prepend_chime {
        generate_triangle_pcm(rate, width, channels, cfg)
    } else {
        Vec::new()
    };
    let data_len = (chime_pcm.len() + voice_pcm.len()) as u32;
    let hdr = create_wav_header(data_len, rate, width, channels);
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(&hdr);
    wav.extend_from_slice(&chime_pcm);
    wav.extend_from_slice(voice_pcm);
    wav
}
