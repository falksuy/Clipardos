use std::path::Path;

use anyhow::Result;
use windows::Win32::Media::MediaFoundation::*;

use super::clip::{Clip, Edit};
use super::io::{jump_to, open_reader, ANY, AUDIO};
use crate::mf::{frames_at, pcm_sample, pcm_type, sample_bytes, time_of};

struct Pcm {
    source: IMFSourceReader,

    samples: Vec<i16>,

    at: i64,
    finished: bool,
}

impl Pcm {

    unsafe fn open(path: &Path, from: i64) -> Result<Pcm> {
        let source = open_reader(path, false, None, false)?;
        source.SetStreamSelection(ANY, false)?;
        source.SetStreamSelection(AUDIO, true)?;
        source.SetCurrentMediaType(AUDIO, None, &pcm_type()?)?;
        jump_to(&source, from)?;
        Ok(Pcm { source, samples: Vec::new(), at: frames_at(from), finished: false })
    }

    fn have(&self) -> i64 {
        self.samples.len() as i64 / 2
    }

    unsafe fn fill(&mut self, wanted: i64) -> Result<()> {
        while !self.finished && self.at + self.have() < wanted + 2 {
            let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
            if let Err(err) = self.source.ReadSample(AUDIO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)) {
                crate::log::warn(&format!("exportar (audio): {err:?}"));
                self.finished = true;
                break;
            }
            if let Some(sample) = sample {
                let starts = frames_at(time);
                let ends = self.at + self.have();

                match self.samples.is_empty() {
                    true => self.at = starts,
                    false if starts > ends => self.samples.resize(self.samples.len() + 2 * (starts - ends) as usize, 0),
                    false => {}
                }
                let bytes = sample_bytes(&sample)?;
                self.samples.extend(bytes.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair)));
            }
            if flags & super::io::EOS != 0 {
                self.finished = true;
            }
        }
        Ok(())
    }

    unsafe fn mix(&mut self, from: f64, speed: f64, out: &mut [f32], gain: impl Fn(i64) -> f32) -> Result<()> {
        let wanted = (out.len() / 2) as i64;
        let last = (from + wanted as f64 * speed).floor() as i64;
        self.fill(last)?;

        let have = self.have();
        for k in 0..wanted {

            let place = from + k as f64 * speed - self.at as f64;
            if place < 0.0 {
                continue;
            }
            let i = place.floor() as i64;
            if i >= have {
                break;
            }

            let (here, next) = (i as usize * 2, ((i + 1).min(have - 1) as usize) * 2);
            let between = (place - i as f64) as f32;
            let volume = gain(k);
            for channel in 0..2 {
                let low = self.samples[here + channel] as f32;
                let high = self.samples[next + channel] as f32;
                out[k as usize * 2 + channel] += (low + (high - low) * between) * volume;
            }
        }

        let used = (last - self.at).clamp(0, have);
        self.samples.drain(..used as usize * 2);
        self.at += used;
        Ok(())
    }
}

pub struct Mixer {
    items: Vec<(Clip, Option<Pcm>)>,
}

impl Mixer {

    pub fn new(edit: &Edit) -> Option<Mixer> {
        let items: Vec<(Clip, Option<Pcm>)> = edit.audio.iter().flatten().map(|c| (c.clone(), None)).collect();
        (!items.is_empty()).then_some(Mixer { items })
    }

    pub unsafe fn write(&mut self, sink: &IMFSinkWriter, stream: u32, from: i64, to: i64, at: i64) -> Result<()> {
        let (first, last, start) = (frames_at(from), frames_at(to), frames_at(at));
        let mut block: Vec<f32> = Vec::new();
        let mut frame = first;
        while frame < last {
            let count = (last - frame).min(4800);
            block.clear();
            block.resize(count as usize * 2, 0.0);
            for (clip, pcm) in &mut self.items {
                let (starts, ends) = (frames_at(clip.start), frames_at(clip.end()));
                if ends <= frame {

                    *pcm = None;
                    continue;
                }
                if starts >= frame + count || clip.gain <= 0.0 {
                    continue;
                }
                let (from_frame, to_frame) = (frame.max(starts), (frame + count).min(ends));
                if pcm.is_none() {

                    let src = clip.src_at(clip.start + time_of(from_frame - starts));
                    match Pcm::open(&clip.path, src) {
                        Ok(reader) => *pcm = Some(reader),
                        Err(e) => {
                            crate::log::log(&format!("exportar: sin audio de {} ({e:?})", clip.name()));
                            clip.gain = 0.0;
                            continue;
                        }
                    }
                }
                let clip = &*clip;
                let volume = |k: i64| clip.gain_at(clip.start + time_of(from_frame + k - starts));
                if let Some(reader) = pcm {
                    let src = frames_at(clip.src_in) as f64 + (from_frame - starts) as f64 * clip.speed;
                    let slice = ((from_frame - frame) * 2) as usize..((to_frame - frame) * 2) as usize;
                    reader.mix(src, clip.speed, &mut block[slice], volume)?;
                }
            }
            let pcm_bytes: Vec<u8> = block.iter().flat_map(|&v| crate::mf::soft_limit(v).to_le_bytes()).collect();
            sink.WriteSample(stream, &pcm_sample(&pcm_bytes, time_of(start + frame - first))?)?;
            frame += count;
        }
        Ok(())
    }
}
