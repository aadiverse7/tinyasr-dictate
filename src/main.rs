#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod tray;
mod win;

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::thread;

use audio::AudioEngine;
use tray::{Mode, Status, Tray, TrayAction};
use win::AppEvent;

const LANG: &str = "en";
const WAIT_TIMEOUT_MS: u32 = 250;
const MIN_SAMPLES: usize = (tinyasr::SAMPLE_RATE / 10) as usize; // skip <0.1s accidental taps

/// Uses up to 4 threads (optimal on modern desktop/laptop CPUs without oversubscribing dual-core chips).
fn default_threads() -> usize {
    thread::available_parallelism()
        .map(|n| n.get().clamp(1, 4))
        .unwrap_or(4)
}

fn main() {
    if let Err(err) = run() {
        win::show_error("TinyASR Dictate", &err);
        std::process::exit(1);
    }
}

fn model_paths() -> Result<(PathBuf, PathBuf), String> {
    let exe = std::env::current_exe().map_err(|e| format!("Cannot resolve executable path: {e}"))?;
    let exe_dir = exe
        .parent()
        .ok_or_else(|| "Executable has no parent directory".to_string())?;
    let models_dir = exe_dir.join("models");
    let asr = models_dir.join("en-ru-uk.tzf");
    let vad = models_dir.join("silero_vad.onnx");
    if !asr.is_file() || !vad.is_file() {
        return Err(format!(
            "Model files not found next to the executable.\nExpected:\n  {}\n  {}",
            asr.display(),
            vad.display()
        ));
    }
    Ok((asr, vad))
}

fn transcribe(models: &tinyasr::Models, pcm: &[f32]) -> Result<String, String> {
    let mut tx = tinyasr::Transcription::new(models, LANG, tinyasr::DEFAULT_BEAM)?;
    tx.push(pcm);
    tx.finish();

    let mut out = String::new();
    for piece in tx {
        for word in piece {
            if !out.is_empty() && !word.join {
                out.push(' ');
            }
            out.push_str(&word.text);
        }
    }
    Ok(out.trim().to_string())
}

fn stop_and_dispatch(
    audio: &mut AudioEngine,
    job_tx: &mpsc::Sender<Vec<f32>>,
    busy: &mut bool,
    tray: &mut Tray,
) {
    if !audio.is_recording() {
        return;
    }
    let pcm = audio.stop();
    if pcm.len() >= MIN_SAMPLES {
        *busy = true;
        tray.set_status(Status::Transcribing);
        if job_tx.send(pcm).is_err() {
            *busy = false;
            tray.set_status(Status::Idle);
        }
    } else {
        tray.set_status(Status::Idle);
    }
}

fn start_recording(audio: &mut AudioEngine, busy: bool, tray: &mut Tray) {
    if audio.is_recording() || busy {
        return;
    }
    match audio.start() {
        Ok(()) => tray.set_status(Status::Recording),
        Err(e) => {
            #[cfg(debug_assertions)]
            eprintln!("Mic start error: {e}");
            tray.set_error_tooltip(&e);
        }
    }
}

fn drain_worker_results(
    done_rx: &mpsc::Receiver<Option<String>>,
    busy: &mut bool,
    audio: &AudioEngine,
    tray: &mut Tray,
) {
    while let Ok(err) = done_rx.try_recv() {
        *busy = false;
        if !audio.is_recording() {
            tray.set_status(Status::Idle);
            if let Some(msg) = err {
                tray.set_error_tooltip(&msg);
            }
        }
    }
}

fn run() -> Result<(), String> {
    let Some(_instance) = win::SingleInstance::acquire() else {
        return Ok(());
    };

    let (asr_path, vad_path) = model_paths()?;
    let mut models = tinyasr::Models::load_file(&asr_path, &vad_path)
        .map_err(|e| format!("Failed to load TinyASR models: {e}"))?;
    models.set_threads(default_threads());
    let models = Arc::new(models);

    let mut audio = AudioEngine::new();
    let mut mode = Mode::Toggle; // Default: press Left Alt+H to start, press again to stop
    let mut tray = Tray::new(mode).map_err(|e| format!("Failed to create system tray icon: {e}"))?;
    let _hook = win::KeyboardHook::install()?;

    let (job_tx, job_rx) = mpsc::channel::<Vec<f32>>();
    let (done_tx, done_rx) = mpsc::channel::<Option<String>>();

    let worker_models = Arc::clone(&models);
    let worker = thread::spawn(move || {
        while let Ok(pcm) = job_rx.recv() {
            let mut notified = false;
            let mut notify_done = |err: Option<String>| {
                if !notified {
                    notified = true;
                    let _ = done_tx.send(err);
                    win::wake_worker_done();
                }
            };
            match transcribe(&worker_models, &pcm) {
                Ok(text) => {
                    #[cfg(debug_assertions)]
                    eprintln!("Transcribed ({} samples): {text:?}", pcm.len());
                    win::paste_and_restore(&text, || notify_done(None));
                }
                Err(e) => {
                    #[cfg(debug_assertions)]
                    eprintln!("Transcription error: {e}");
                    notify_done(Some(e));
                }
            }
        }
    });

    let mut busy = false;
    let mut events = Vec::with_capacity(8);
    let mut actions = Vec::with_capacity(4);
    let mut running = true;

    while running {
        win::wait_and_pump_events(&mut events, WAIT_TIMEOUT_MS);

        drain_worker_results(&done_rx, &mut busy, &audio, &mut tray);

        // Auto-stop if recording hit the 2-minute buffer cap instead of silently dropping audio.
        if audio.is_max_duration_reached() {
            stop_and_dispatch(&mut audio, &job_tx, &mut busy, &mut tray);
        }

        // Recover Push-to-Talk if Left Alt key-up was lost during UAC or lock screen.
        if win::recover_stale_chord() && mode == Mode::PushToTalk && audio.is_recording() {
            stop_and_dispatch(&mut audio, &job_tx, &mut busy, &mut tray);
        }

        tray.poll_actions(&mut actions);
        for action in actions.drain(..) {
            match action {
                TrayAction::Quit => running = false,
                TrayAction::SetMode(new_mode) => {
                    if new_mode != mode {
                        if audio.is_recording() && !busy {
                            audio.cancel();
                            tray.set_status(Status::Idle);
                        }
                        mode = new_mode;
                    }
                    // Always resync checkmarks: clicking an already-checked CheckMenuItem
                    // natively toggles it off in Win32.
                    tray.set_mode(mode);
                }
            }
        }

        if !running {
            break;
        }

        for ev in events.drain(..) {
            match ev {
                AppEvent::Quit => {
                    running = false;
                    break;
                }
                AppEvent::WorkerDone => {
                    drain_worker_results(&done_rx, &mut busy, &audio, &mut tray);
                }
                AppEvent::HotkeyDown => match mode {
                    Mode::Toggle => {
                        if audio.is_recording() {
                            stop_and_dispatch(&mut audio, &job_tx, &mut busy, &mut tray);
                        } else {
                            start_recording(&mut audio, busy, &mut tray);
                        }
                    }
                    Mode::PushToTalk => {
                        start_recording(&mut audio, busy, &mut tray);
                    }
                },
                AppEvent::HotkeyRelease => {
                    if mode == Mode::PushToTalk && audio.is_recording() {
                        stop_and_dispatch(&mut audio, &job_tx, &mut busy, &mut tray);
                    }
                }
            }
        }
    }

    drop(audio);
    drop(_hook);
    drop(job_tx);
    let _ = worker.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn read_pcm16_wav(path: &str) -> Vec<f32> {
        let bytes = std::fs::read(path).expect("read wav");
        let mut pos = 12;
        while pos + 8 <= bytes.len() {
            let id = &bytes[pos..pos + 4];
            let sz = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let body = &bytes[pos + 8..(pos + 8 + sz).min(bytes.len())];
            if id == b"data" {
                return body
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                    .collect();
            }
            pos += 8 + sz + (sz & 1);
        }
        panic!("no data chunk in wav");
    }

    #[test]
    fn end_to_end_transcribe_wav() {
        let Ok(wav) = std::env::var("TINYASR_TEST_WAV") else {
            return;
        };
        let pcm = read_pcm16_wav(&wav);
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("models");
        let t0 = Instant::now();
        let mut models = tinyasr::Models::load_file(
            dir.join("en-ru-uk.tzf"),
            dir.join("silero_vad.onnx"),
        )
        .expect("load models");
        models.set_threads(default_threads());
        let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let text1 = transcribe(&models, &pcm).expect("transcribe cold");
        let cold_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        let text2 = transcribe(&models, &pcm).expect("transcribe warm");
        let warm_ms = t2.elapsed().as_secs_f64() * 1000.0;

        println!(
            "audio={:.2}s load={load_ms:.1}ms cold={cold_ms:.1}ms warm={warm_ms:.1}ms text={text2:?}",
            pcm.len() as f64 / 16000.0
        );
        assert_eq!(text1, text2);
        assert!(text2.to_lowercase().contains("hello"), "unexpected transcript: {text2:?}");
        assert!(text2.to_lowercase().contains("windows"), "unexpected transcript: {text2:?}");
    }
}
