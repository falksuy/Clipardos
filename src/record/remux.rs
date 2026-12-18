use std::path::Path;

use anyhow::{anyhow, Context, Result};
use windows::core::HSTRING;
use windows::Win32::Media::MediaFoundation::*;

use crate::log;
use crate::mf;

const MUESTRAS_POR_AVISO: u32 = 6000;

pub fn a_mp4(origen: &Path, destino: &Path) -> Result<()> {
    let _mf = mf::Mf::init();
    if let Some(parent) = destino.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("no se pudo crear {}", parent.display()))?;
    }
    let stem = destino.file_stem().and_then(|s| s.to_str()).unwrap_or("recuperacion");
    let staging = destino.with_file_name(format!("{stem}.{}.mp4", crate::editor::library::TMP_TAG));
    let _ = std::fs::remove_file(&staging);
    let result = unsafe { copiar(origen, &staging) }
        .with_context(|| format!("no se pudo pasar {} a MP4", origen.display()));
    if let Err(err) = result {
        let _ = std::fs::remove_file(&staging);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&staging, destino) {
        let _ = std::fs::remove_file(&staging);
        return Err(err.into());
    }
    Ok(())
}

unsafe fn copiar(origen: &Path, destino: &Path) -> Result<()> {
    let reader = MFCreateSourceReaderFromURL(&HSTRING::from(origen.as_os_str()), None)?;

    reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;

    let mut attributes = None;
    MFCreateAttributes(&mut attributes, 1)?;
    let attributes = attributes.ok_or_else(|| anyhow!("sin atributos del escritor"))?;
    attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
    let writer = MFCreateSinkWriterFromURL(&HSTRING::from(destino.as_os_str()), None, &attributes)?;

    let mut pistas: Vec<(u32, u32, bool)> = Vec::new();
    let mut video_pos: Option<usize> = None;
    for indice in 0..8u32 {
        let Ok(tipo) = reader.GetNativeMediaType(indice, 0) else { continue };
        let mayor = tipo.GetGUID(&MF_MT_MAJOR_TYPE)?;
        if mayor != MFMediaType_Video && mayor != MFMediaType_Audio {
            continue;
        }
        let is_video = mayor == MFMediaType_Video;
        reader.SetStreamSelection(indice, true)?;
        reader.SetCurrentMediaType(indice, None, &tipo)?;
        let salida = writer.AddStream(&tipo)?;
        writer.SetInputMediaType(salida, &tipo, None)?;
        if is_video && video_pos.is_none() {
            video_pos = Some(pistas.len());
        }
        pistas.push((indice, salida, is_video));
    }
    if pistas.is_empty() {
        return Err(anyhow!("el archivo no tiene ni video ni audio"));
    }
    writer.BeginWriting()?;

    let mut copiadas = 0u32;
    let mut pendientes: Vec<Option<(IMFSample, i64)>> = pistas.iter().map(|_| None).collect();
    let mut hubo_video = video_pos.is_none();
    loop {
        let mut actual = 0u32;
        let mut flags = 0u32;
        let mut tiempo = 0i64;
        let mut muestra: Option<IMFSample> = None;
        if let Err(error) = reader.ReadSample(MF_SOURCE_READER_ANY_STREAM.0 as u32, 0, Some(&mut actual), Some(&mut flags), Some(&mut tiempo), Some(&mut muestra)) {
            log::warn(&format!("recuperar: no se pudo leer una muestra ({error:?})"));
            break;
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
        let Some(muestra) = muestra else { continue };
        let Some(posicion) = pistas.iter().position(|(indice, _, _)| *indice == actual) else { continue };

        if pistas[posicion].2 {
            hubo_video = true;
        } else if !hubo_video {
            continue;
        }
        muestra.SetSampleTime(tiempo)?;
        if let Some((anterior, tiempo_anterior)) = pendientes[posicion].take() {
            let duracion = (tiempo - tiempo_anterior).max(1);
            anterior.SetSampleDuration(duracion)?;
            writer.WriteSample(pistas[posicion].1, &anterior)?;
            copiadas += 1;
            if copiadas.is_multiple_of(MUESTRAS_POR_AVISO) {
                log::log(&format!("recuperar: {copiadas} muestras copiadas ({:.1} s)", tiempo as f64 / 10_000_000.0));
            }
        }
        pendientes[posicion] = Some((muestra, tiempo));
    }

    for (posicion, hueco) in pendientes.iter_mut().enumerate() {
        if let Some((muestra, _)) = hueco.take() {
            writer.WriteSample(pistas[posicion].1, &muestra)?;
            copiadas += 1;
        }
    }
    if copiadas == 0 {
        return Err(anyhow!("no se pudo copiar ninguna muestra"));
    }
    writer.Finalize()?;
    log::log(&format!("recuperar: {copiadas} muestras copiadas"));
    Ok(())
}
