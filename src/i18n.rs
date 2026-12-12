use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idioma {
    Es,
    En,
    Pt,
}

impl Idioma {

    pub fn de_codigo(texto: &str) -> Option<Self> {
        match texto.trim().to_ascii_lowercase().as_str() {
            "es" | "spa" | "esp" | "español" | "espanol" | "spanish" => Some(Idioma::Es),
            "en" | "eng" | "inglés" | "ingles" | "english" => Some(Idioma::En),
            "pt" | "por" | "pg" | "português" | "portugues" | "portuguese" => Some(Idioma::Pt),
            _ => None,
        }
    }

}

const ES: u8 = 0;
const EN: u8 = 1;
const PT: u8 = 2;

static ACTUAL: AtomicU8 = AtomicU8::new(ES);
static TABLAS: OnceLock<Diccionarios> = OnceLock::new();

struct Diccionarios {
    en: HashMap<String, String>,
    pt: HashMap<String, String>,
}

fn tablas() -> &'static Diccionarios {
    TABLAS.get_or_init(|| Diccionarios {
        en: serde_json::from_str(include_str!("i18n/en.json")).unwrap_or_default(),
        pt: serde_json::from_str(include_str!("i18n/pt.json")).unwrap_or_default(),
    })
}

pub fn actual() -> Idioma {
    match ACTUAL.load(Ordering::Relaxed) {
        EN => Idioma::En,
        PT => Idioma::Pt,
        _ => Idioma::Es,
    }
}

pub fn poner(idioma: Idioma) {
    ACTUAL.store(
        match idioma {
            Idioma::Es => ES,
            Idioma::En => EN,
            Idioma::Pt => PT,
        },
        Ordering::Relaxed,
    );
}

pub fn detectar() -> Idioma {
    let mut buffer = [0u16; 85];
    let largo = unsafe { windows::Win32::Globalization::GetUserDefaultLocaleName(&mut buffer) };
    if largo > 1 {
        let nombre = String::from_utf16_lossy(&buffer[..(largo as usize - 1)]);
        let prefijo = nombre.split('-').next().unwrap_or_default();
        if let Some(idioma) = Idioma::de_codigo(prefijo) {
            return idioma;
        }
    }
    let langid = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() } as u32;
    por_numero(langid & 0x3FF).unwrap_or(Idioma::Es)
}

fn por_numero(numero: u32) -> Option<Idioma> {
    match numero {
        0x0A => Some(Idioma::Es),
        0x16 => Some(Idioma::Pt),
        0x09 => Some(Idioma::En),
        _ => None,
    }
}

pub fn resolver(eleccion: &str) -> Idioma {
    Idioma::de_codigo(eleccion).unwrap_or_else(detectar)
}

pub fn aplicar(cfg: &crate::config::Config) {
    poner(resolver(&cfg.language));
}

pub fn tf(texto: &str, valores: &[&str]) -> String {
    let mut salida = t(texto).to_string();
    for valor in valores {
        match salida.find("{}") {
            Some(pos) => salida.replace_range(pos..pos + 2, valor),
            None => break,
        }
    }
    salida
}

pub fn estado(texto: &str) -> String {
    if let Some(resto) = texto.strip_prefix("Grabando - ") {
        return tf("Grabando - {}", &[resto]);
    }
    if let Some(resto) = texto.strip_suffix(" · cerrando archivo") {
        return format!("{} · {}", t(resto), t("cerrando archivo"));
    }
    t(texto).to_string()
}

pub fn t(texto: &str) -> &str {
    if texto.is_empty() || actual() == Idioma::Es {
        return texto;
    }
    let dic = tablas();
    let tabla = match actual() {
        Idioma::En => &dic.en,
        Idioma::Pt => &dic.pt,
        Idioma::Es => return texto,
    };
    match tabla.get(texto) {
        Some(otro) => otro.as_str(),
        None => texto,
    }
}
