use std::path::Path;

use super::io::{open_reader, ANY, AUDIO, EOS};
use crate::clipcache::{Wave, WaveBuilder};
use crate::mf::pcm_type;

pub fn waveform(path: &Path) -> Option<Wave> {
    unsafe {
        let source = open_reader(path, false, None, false).ok()?;
        source.SetStreamSelection(ANY, false).ok()?;
        source.SetStreamSelection(AUDIO, true).ok()?;
        source.SetCurrentMediaType(AUDIO, None, &pcm_type().ok()?).ok()?;
        let mut builder = WaveBuilder::new();
        let mut first = true;
        loop {
            let mut flags = 0u32;
            let mut sample = None;
            source.ReadSample(AUDIO, 0, None, Some(&mut flags), None, Some(&mut sample)).ok()?;
            if flags & EOS != 0 {
                break;
            }
            let Some(sample) = sample else {

                if first {
                    return None;
                }
                continue;
            };
            first = false;
            let pcm = crate::mf::sample_bytes(&sample).ok()?;
            let pairs = pcm.as_chunks::<4>().0;
            for frame in pairs {
                builder.push(i16::from_le_bytes([frame[0], frame[1]]), i16::from_le_bytes([frame[2], frame[3]]));
            }
        }
        Some(builder.finish())
    }
}
