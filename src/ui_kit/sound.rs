use std::os::windows::ffi::OsStrExt;

use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;

use crate::config::{Config, SoundKind};

pub fn play(config: &Config) {
    if !config.sound_on_save {
        return;
    }
    match config.sound_kind {
        SoundKind::WindowsDefault => unsafe {
            let _ = MessageBeep(MB_ICONASTERISK);
        },
        SoundKind::Custom => {

            let path: Vec<u16> = std::ffi::OsStr::new(&config.custom_sound).encode_wide().chain(Some(0)).collect();
            unsafe {
                let _ = PlaySoundW(PCWSTR(path.as_ptr()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
            }
        }
        kind => {
            let Some(wav) = synth(kind) else { return };

            std::thread::spawn(move || unsafe {
                let _ = PlaySoundW(PCWSTR(wav.as_ptr() as *const u16), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
                std::thread::sleep(std::time::Duration::from_millis(900));
            });
        }
    }
}

struct Note {
    at: f32,
    hz: f32,
    len: f32,
    gain: f32,
    wave: Wave,
}

#[derive(Clone, Copy)]
enum Wave {
    Sine,
    Square,
}

fn notes(kind: SoundKind) -> (f32, Vec<Note>) {
    match kind {

        SoundKind::Modern => (
            0.34,
            vec![
                Note { at: 0.0, hz: 1046.5, len: 0.085, gain: 0.85, wave: Wave::Sine },
                Note { at: 0.075, hz: 1568.0, len: 0.16, gain: 0.75, wave: Wave::Sine },
            ],
        ),

        SoundKind::Subtle => (
            0.30,
            vec![Note { at: 0.0, hz: 523.25, len: 0.26, gain: 0.80, wave: Wave::Sine }],
        ),

        _ => (
            0.30,
            vec![
                Note { at: 0.0, hz: 1200.0, len: 0.05, gain: 0.55, wave: Wave::Square },
                Note { at: 0.105, hz: 1200.0, len: 0.05, gain: 0.55, wave: Wave::Square },
            ],
        ),
    }
}

pub fn synth(kind: SoundKind) -> Option<Vec<u8>> {
    const RATE: u32 = 44_100;
    let (total, notes) = notes(kind);
    let frames = (total * RATE as f32).ceil() as usize;
    let mut samples = vec![0f32; frames];
    for note in &notes {
        let start = (note.at * RATE as f32) as usize;
        let len = (note.len * RATE as f32) as usize;
        for i in 0..len {
            let index = start + i;
            if index >= samples.len() {
                break;
            }
            let t = i as f32 / RATE as f32;
            let phase = std::f32::consts::TAU * note.hz * t;
            let value = match note.wave {
                Wave::Sine => phase.sin(),

                Wave::Square => phase.sin().tanh() * 0.7,
            };

            let attack = (t / 0.003).min(1.0);
            let decay = (-6.5 * t / note.len).exp();
            samples[index] += value * note.gain * attack * decay * 0.35;
        }
    }

    let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
    if peak > 0.0 {
        let gain = 0.6 / peak;
        for sample in &mut samples {
            *sample = (*sample * gain).clamp(-1.0, 1.0);
        }
    }

    let fade = (RATE as f32 * 0.02) as usize;
    for i in 0..fade.min(samples.len()) {
        let index = samples.len() - 1 - i;
        samples[index] *= i as f32 / fade as f32;
    }

    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    fn push16(out: &mut Vec<u8>, v: u16) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    fn push32(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }
    wav.extend_from_slice(b"RIFF");
    push32(&mut wav, 36 + data_len);
    wav.extend_from_slice(b"WAVEfmt ");
    push32(&mut wav, 16);
    push16(&mut wav, 1);
    push16(&mut wav, 1);
    push32(&mut wav, RATE);
    push32(&mut wav, RATE * 2);
    push16(&mut wav, 2);
    push16(&mut wav, 16);
    wav.extend_from_slice(b"data");
    push32(&mut wav, data_len);
    for sample in samples {
        let clamped = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        wav.extend_from_slice(&clamped.to_le_bytes());
    }
    Some(wav)
}
