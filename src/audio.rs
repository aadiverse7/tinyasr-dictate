use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use cpal::{
    SampleFormat, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

pub const TARGET_SR: u32 = tinyasr::SAMPLE_RATE; // 16_000 Hz
const INITIAL_CAPACITY_SAMPLES: usize = TARGET_SR as usize * 30;
const MAX_RECORDING_SAMPLES: usize = TARGET_SR as usize * 120; // 2 minutes

/// Stateful mono converter/resampler from arbitrary device rate/channels to 16 kHz mono f32.
struct MonoResampler {
    in_rate: f64,
    out_rate: f64,
    acc: f64,
    sum: f64,
    weight: f64,
    passthrough: bool,
}

impl MonoResampler {
    fn new(in_rate: u32) -> Self {
        Self {
            in_rate: in_rate as f64,
            out_rate: TARGET_SR as f64,
            acc: 0.0,
            sum: 0.0,
            weight: 0.0,
            passthrough: in_rate == TARGET_SR,
        }
    }

    fn reset(&mut self) {
        self.acc = 0.0;
        self.sum = 0.0;
        self.weight = 0.0;
    }

    /// Area-averaging (boxcar) downsampler for `in_rate >= out_rate`, or linear interpolation for upsampling.
    fn push_frame(&mut self, mono: f32, out: &mut Vec<f32>) {
        if self.passthrough {
            out.push(mono.clamp(-1.0, 1.0));
            return;
        }

        let s = mono.clamp(-1.0, 1.0) as f64;
        if self.in_rate > self.out_rate {
            let step = self.out_rate;
            let need = self.in_rate - self.acc;
            if step < need {
                self.sum += s * step;
                self.weight += step;
                self.acc += step;
            } else {
                self.sum += s * need;
                self.weight += need;
                let y = if self.weight > 0.0 {
                    self.sum / self.weight
                } else {
                    s
                };
                out.push(y as f32);
                let rem = step - need;
                self.sum = s * rem;
                self.weight = rem;
                self.acc = rem;
            }
        } else {
            let prev = self.sum;
            while self.acc < self.out_rate {
                let t = (self.acc / self.out_rate).clamp(0.0, 1.0);
                let y = prev + (s - prev) * t;
                out.push(y as f32);
                self.acc += self.in_rate;
            }
            self.acc -= self.out_rate;
            self.sum = s;
        }
    }
}

struct SharedCapture {
    buffer: Mutex<Vec<f32>>,
    active: AtomicBool,
    reset: AtomicBool,
    broken: AtomicBool,
    max_reached: AtomicBool,
}

/// Persistent WASAPI capture engine that keeps the stream built and paused (`IAudioClient::Stop`)
/// when idle, making toggle-on (`Start`) ~0.01 ms instead of ~970 ms cold initialization.
pub struct AudioEngine {
    stream: Option<Stream>,
    device_id: Option<String>,
    shared: Arc<SharedCapture>,
    recording: bool,
}

impl AudioEngine {
    /// Initializes and immediately pauses the default microphone stream.
    /// If no mic is connected yet, succeeds lazily and retries on `start()`.
    pub fn new() -> Self {
        let shared = Arc::new(SharedCapture {
            buffer: Mutex::new(Vec::with_capacity(INITIAL_CAPACITY_SAMPLES)),
            active: AtomicBool::new(false),
            reset: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            max_reached: AtomicBool::new(false),
        });
        let mut engine = Self {
            stream: None,
            device_id: None,
            shared,
            recording: false,
        };
        let _ = engine.ensure_stream();
        engine
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    /// Returns `true` when the active recording has hit `MAX_RECORDING_SAMPLES` (2 minutes).
    pub fn is_max_duration_reached(&self) -> bool {
        self.recording && self.shared.max_reached.load(Ordering::Acquire)
    }

    pub fn start(&mut self) -> Result<(), String> {
        if self.recording {
            return Ok(());
        }

        // Detect Windows default microphone changes (e.g. newly connected USB/Bluetooth headset)
        // with a fast metadata query instead of rebuilding the stream unnecessarily.
        let default_changed = current_default_device_id()
            .is_some_and(|id| self.device_id.as_deref() != Some(id.as_str()));

        if self.stream.is_none() || self.shared.broken.load(Ordering::Acquire) || default_changed {
            self.stream = None;
            self.device_id = None;
            self.ensure_stream()?;
        }

        // Keep `active = false` until `stream.play()` succeeds so (1) failed retries never leave
        // `active` stuck `true`, and (2) stale packets flushed immediately on `IAudioClient::Start`
        // are ignored.
        self.shared.active.store(false, Ordering::Release);
        self.shared.max_reached.store(false, Ordering::Release);

        if let Err(e) = self.stream.as_ref().unwrap().play() {
            // Device may have changed or disconnected — rebuild once cleanly.
            self.stream = None;
            self.device_id = None;
            self.ensure_stream()?;
            self.stream
                .as_ref()
                .unwrap()
                .play()
                .map_err(|e2| format!("Failed to start microphone stream: {e2} (initial: {e})"))?;
        }

        {
            let mut buf = self.shared.buffer.lock().unwrap_or_else(|e| e.into_inner());
            buf.clear();
        }
        self.shared.reset.store(true, Ordering::Release);
        self.shared.active.store(true, Ordering::Release);
        self.recording = true;
        Ok(())
    }

    /// Stops capturing immediately, pauses the WASAPI client, and returns the captured 16 kHz mono audio.
    pub fn stop(&mut self) -> Vec<f32> {
        if !self.recording {
            return Vec::new();
        }
        self.recording = false;
        self.shared.active.store(false, Ordering::Release);
        self.shared.max_reached.store(false, Ordering::Release);
        if let Some(ref stream) = self.stream {
            let _ = stream.pause();
        }
        let mut buf = self.shared.buffer.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *buf, Vec::with_capacity(INITIAL_CAPACITY_SAMPLES))
    }

    /// Cancels an active capture without cloning/returning audio.
    pub fn cancel(&mut self) {
        if !self.recording {
            return;
        }
        self.recording = false;
        self.shared.active.store(false, Ordering::Release);
        self.shared.max_reached.store(false, Ordering::Release);
        if let Some(ref stream) = self.stream {
            let _ = stream.pause();
        }
        let mut buf = self.shared.buffer.lock().unwrap_or_else(|e| e.into_inner());
        buf.clear();
    }

    fn ensure_stream(&mut self) -> Result<(), String> {
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "No default microphone input device found".to_string())?;
        let dev_id = device.id().ok().map(|id| id.to_string());

        // Skip `supported_input_configs()` (~540 ms on Intel SST); `default_input_config()` is ~0.2 ms
        // and our stateful boxcar resampler handles arbitrary rates/channels cleanly.
        let (sample_format, config) = default_config(&device)?;
        let channels = config.channels as usize;
        let sample_rate = config.sample_rate;

        self.shared.broken.store(false, Ordering::Release);
        let shared = Arc::clone(&self.shared);
        let shared_err = Arc::clone(&self.shared);
        let mut resampler = MonoResampler::new(sample_rate);

        let err_fn = move |err| {
            shared_err.broken.store(true, Ordering::Release);
            #[cfg(debug_assertions)]
            eprintln!("cpal input stream error: {err}");
            let _ = err;
        };

        let stream = match sample_format {
            SampleFormat::F32 => device
                .build_input_stream(
                    config,
                    move |data: &[f32], _| {
                        if !shared.active.load(Ordering::Acquire) {
                            return;
                        }
                        if shared.reset.swap(false, Ordering::AcqRel) {
                            resampler.reset();
                        }
                        let Ok(mut out) = shared.buffer.lock() else { return };
                        if out.len() >= MAX_RECORDING_SAMPLES {
                            shared.max_reached.store(true, Ordering::Release);
                            return;
                        }
                        if channels == 1 {
                            for &s in data {
                                resampler.push_frame(s, &mut out);
                            }
                        } else {
                            let inv = 1.0_f32 / channels as f32;
                            for frame in data.chunks_exact(channels) {
                                let sum: f32 = frame.iter().copied().sum();
                                resampler.push_frame(sum * inv, &mut out);
                            }
                        }
                        if out.len() >= MAX_RECORDING_SAMPLES {
                            shared.max_reached.store(true, Ordering::Release);
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to build f32 input stream: {e}"))?,
            SampleFormat::I16 => device
                .build_input_stream(
                    config,
                    move |data: &[i16], _| {
                        if !shared.active.load(Ordering::Acquire) {
                            return;
                        }
                        if shared.reset.swap(false, Ordering::AcqRel) {
                            resampler.reset();
                        }
                        let Ok(mut out) = shared.buffer.lock() else { return };
                        if out.len() >= MAX_RECORDING_SAMPLES {
                            shared.max_reached.store(true, Ordering::Release);
                            return;
                        }
                        let scale = 1.0_f32 / 32768.0_f32;
                        if channels == 1 {
                            for &s in data {
                                resampler.push_frame(s as f32 * scale, &mut out);
                            }
                        } else {
                            let inv = scale / channels as f32;
                            for frame in data.chunks_exact(channels) {
                                let sum: f32 = frame.iter().map(|&x| x as f32).sum();
                                resampler.push_frame(sum * inv, &mut out);
                            }
                        }
                        if out.len() >= MAX_RECORDING_SAMPLES {
                            shared.max_reached.store(true, Ordering::Release);
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to build i16 input stream: {e}"))?,
            SampleFormat::U16 => device
                .build_input_stream(
                    config,
                    move |data: &[u16], _| {
                        if !shared.active.load(Ordering::Acquire) {
                            return;
                        }
                        if shared.reset.swap(false, Ordering::AcqRel) {
                            resampler.reset();
                        }
                        let Ok(mut out) = shared.buffer.lock() else { return };
                        if out.len() >= MAX_RECORDING_SAMPLES {
                            shared.max_reached.store(true, Ordering::Release);
                            return;
                        }
                        let scale = 1.0_f32 / 32768.0_f32;
                        if channels == 1 {
                            for &s in data {
                                resampler.push_frame((s as f32 - 32768.0) * scale, &mut out);
                            }
                        } else {
                            let inv = scale / channels as f32;
                            for frame in data.chunks_exact(channels) {
                                let sum: f32 = frame.iter().map(|&x| x as f32 - 32768.0).sum();
                                resampler.push_frame(sum * inv, &mut out);
                            }
                        }
                        if out.len() >= MAX_RECORDING_SAMPLES {
                            shared.max_reached.store(true, Ordering::Release);
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to build u16 input stream: {e}"))?,
            SampleFormat::I32 => device
                .build_input_stream(
                    config,
                    move |data: &[i32], _| {
                        if !shared.active.load(Ordering::Acquire) {
                            return;
                        }
                        if shared.reset.swap(false, Ordering::AcqRel) {
                            resampler.reset();
                        }
                        let Ok(mut out) = shared.buffer.lock() else { return };
                        if out.len() >= MAX_RECORDING_SAMPLES {
                            shared.max_reached.store(true, Ordering::Release);
                            return;
                        }
                        let scale = 1.0_f32 / 2_147_483_648.0_f32;
                        if channels == 1 {
                            for &s in data {
                                resampler.push_frame(s as f32 * scale, &mut out);
                            }
                        } else {
                            let inv = scale / channels as f32;
                            for frame in data.chunks_exact(channels) {
                                let sum: f32 = frame.iter().map(|&x| x as f32).sum();
                                resampler.push_frame(sum * inv, &mut out);
                            }
                        }
                        if out.len() >= MAX_RECORDING_SAMPLES {
                            shared.max_reached.store(true, Ordering::Release);
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("Failed to build i32 input stream: {e}"))?,
            other => {
                return Err(format!("Unsupported microphone sample format: {other:?}"));
            }
        };

        // Keep stopped until the user toggles recording on.
        let _ = stream.pause();
        self.stream = Some(stream);
        self.device_id = dev_id;
        Ok(())
    }
}

fn current_default_device_id() -> Option<String> {
    cpal::default_host()
        .default_input_device()?
        .id()
        .ok()
        .map(|id| id.to_string())
}

fn default_config(device: &cpal::Device) -> Result<(SampleFormat, StreamConfig), String> {
    let default_cfg = device
        .default_input_config()
        .map_err(|e| format!("Failed to query default input config: {e}"))?;
    Ok((default_cfg.sample_format(), default_cfg.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn resampler_16k_passthrough() {
        let mut r = MonoResampler::new(16_000);
        let mut out = Vec::new();
        for x in [0.0_f32, 0.25, -0.5, 2.0, -2.0] {
            r.push_frame(x, &mut out);
        }
        assert_eq!(out, vec![0.0, 0.25, -0.5, 1.0, -1.0]);
    }

    #[test]
    fn resampler_48k_exact_3_to_1_boxcar() {
        let mut r = MonoResampler::new(48_000);
        let mut out = Vec::new();
        let input: Vec<f32> = (0..4800).map(|i| ((i / 3) % 2) as f32 * 0.5).collect();
        for s in input {
            r.push_frame(s, &mut out);
        }
        assert_eq!(out.len(), 1600);
        assert!((out[0] - 0.0).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn resampler_44100_length_drift_free() {
        let mut r = MonoResampler::new(44_100);
        let mut out = Vec::new();
        for _ in 0..44_100 {
            r.push_frame(0.25, &mut out);
        }
        assert!((out.len() as i32 - 16_000).abs() <= 1, "got {}", out.len());
        assert!(out.iter().all(|&y| (y - 0.25).abs() < 1e-5));
    }

    #[test]
    fn resampler_8k_upsample() {
        let mut r = MonoResampler::new(8_000);
        let mut out = Vec::new();
        for _ in 0..8_000 {
            r.push_frame(0.1, &mut out);
        }
        assert!((out.len() as i32 - 16_000).abs() <= 1, "got {}", out.len());
    }

    #[test]
    fn persistent_audio_engine_fast_toggle() {
        let mut engine = AudioEngine::new();
        let t0 = Instant::now();
        engine.start().expect("start mic");
        let start_ms = t0.elapsed().as_secs_f64() * 1000.0;
        std::thread::sleep(std::time::Duration::from_millis(20));
        let t1 = Instant::now();
        let _pcm = engine.stop();
        let stop_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!("AudioEngine toggle: start={start_ms:.3}ms stop={stop_ms:.3}ms");
        assert!(start_ms < 50.0, "expected instant start, got {start_ms:.2}ms");
        assert!(stop_ms < 50.0, "expected instant stop, got {stop_ms:.2}ms");
    }
}
