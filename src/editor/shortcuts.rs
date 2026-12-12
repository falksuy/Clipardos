use std::collections::BTreeMap;

use eframe::egui::{self, Align, Layout, RichText};
use serde::{Deserialize, Serialize};

use crate::ui_kit::theme::*;

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq, Default)]
pub struct Combo {
    pub key: String,
    #[serde(default)]
    pub ctrl: bool,
    #[serde(default)]
    pub shift: bool,
    #[serde(default)]
    pub alt: bool,
}

impl Combo {

    fn of(key: egui::Key, modifiers: egui::Modifiers) -> Combo {
        Combo { key: key.name().to_owned(), ctrl: modifiers.ctrl || modifiers.command, shift: modifiers.shift, alt: modifiers.alt }
    }
}

pub type Keys = BTreeMap<String, Combo>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    PlayPause,
    PrevFrame,
    NextFrame,
    Back,
    Forward,
    ToStart,
    ToEnd,
    Split,
    Duplicate,
    Copy,
    Paste,
    Delete,
    Freeze,
    Marker,
    MuteClip,
    Link,
    Magnet,
    Undo,
    Redo,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    Fullscreen,
    Import,
    Export,
    Shortcuts,
}

use Act::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Play,
    Edit,
    View,
    File,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Group::Play => "Reproducción",
            Group::Edit => "Edición",
            Group::View => "Vista",
            Group::File => "Archivo",
        }
    }
}

#[derive(Clone, Copy)]
enum Mod {
    Ctrl,
    Shift,
}

const CTRL: &[Mod] = &[Mod::Ctrl];
const SHIFT: &[Mod] = &[Mod::Shift];
const NONE: &[Mod] = &[];

struct Bind {
    act: Act,

    id: &'static str,
    label: &'static str,
    group: Group,

    key: &'static str,
    mods: &'static [Mod],

    hold: bool,
}

impl Bind {
    const fn new(act: Act, id: &'static str, label: &'static str, group: Group, key: &'static str, mods: &'static [Mod], hold: bool) -> Self {
        Bind { act, id, label, group, key, mods, hold }
    }

    fn has(&self, wanted: Mod) -> bool {
        self.mods.iter().any(|m| matches!((m, wanted), (Mod::Ctrl, Mod::Ctrl) | (Mod::Shift, Mod::Shift)))
    }
}

const BINDS: [Bind; 26] = [
    Bind::new(PlayPause, "play_pause", "Play / pausa", Group::Play, "Space", NONE, false),
    Bind::new(PrevFrame, "prev_frame", "Cuadro anterior", Group::Play, "Left", NONE, true),
    Bind::new(NextFrame, "next_frame", "Cuadro siguiente", Group::Play, "Right", NONE, true),
    Bind::new(Back, "back_1s", "Retroceder 1 segundo", Group::Play, "Left", SHIFT, true),
    Bind::new(Forward, "forward_1s", "Avanzar 1 segundo", Group::Play, "Right", SHIFT, true),
    Bind::new(ToStart, "to_start", "Ir al inicio", Group::Play, "Home", NONE, false),
    Bind::new(ToEnd, "to_end", "Ir al final", Group::Play, "End", NONE, false),
    Bind::new(Split, "split", "Dividir en el cursor", Group::Edit, "S", NONE, false),
    Bind::new(Duplicate, "duplicate", "Duplicar clip", Group::Edit, "D", CTRL, false),
    Bind::new(Copy, "copy", "Copiar el clip", Group::Edit, "C", CTRL, false),
    Bind::new(Paste, "paste", "Pegar en el cursor", Group::Edit, "V", CTRL, false),
    Bind::new(Delete, "delete", "Eliminar clip", Group::Edit, "Delete", NONE, false),
    Bind::new(Freeze, "freeze", "Congelar el cuadro del cursor", Group::Edit, "F", NONE, false),
    Bind::new(Marker, "marker", "Poner o sacar un marcador", Group::Edit, "M", NONE, false),
    Bind::new(MuteClip, "mute_clip", "Silenciar o activar el sonido del clip", Group::Edit, "M", SHIFT, false),
    Bind::new(Link, "link_audio", "Separar o unir el audio y el video", Group::Edit, "L", CTRL, false),
    Bind::new(Magnet, "magnet", "Imán: pegar los clips solos", Group::Edit, "N", NONE, false),
    Bind::new(Undo, "undo", "Deshacer", Group::Edit, "Z", CTRL, false),
    Bind::new(Redo, "redo", "Rehacer", Group::Edit, "Y", CTRL, false),
    Bind::new(ZoomIn, "zoom_in", "Acercar línea de tiempo", Group::View, "Plus", CTRL, true),
    Bind::new(ZoomOut, "zoom_out", "Alejar línea de tiempo", Group::View, "Minus", CTRL, true),
    Bind::new(ZoomFit, "zoom_fit", "Ver toda la línea de tiempo", Group::View, "0", CTRL, false),
    Bind::new(Fullscreen, "fullscreen", "Pantalla completa", Group::View, "F11", NONE, false),
    Bind::new(Import, "import", "Agregar videos", Group::File, "I", CTRL, false),
    Bind::new(Export, "export", "Exportar", Group::File, "E", CTRL, false),
    Bind::new(Shortcuts, "shortcuts", "Teclas y ayuda", Group::File, "F1", NONE, false),
];

fn row(act: Act) -> &'static Bind {
    BINDS.iter().find(|bind| bind.act == act).expect("toda acción tiene su fila")
}

impl Act {

    pub fn id(self) -> &'static str {
        row(self).id
    }

    pub fn default_combo(self) -> Combo {
        let bind = row(self);
        Combo { key: bind.key.to_owned(), ctrl: bind.has(Mod::Ctrl), shift: bind.has(Mod::Shift), alt: false }
    }

    pub fn edits_timeline(self) -> bool {
        matches!(self, Split | Duplicate | Paste | Delete | Freeze | MuteClip | Link | Undo | Redo)
    }

    pub fn in_fullscreen(self) -> bool {
        row(self).group == Group::Play || self == Fullscreen
    }

}

pub fn binding(keys: &Keys, act: Act) -> Combo {
    keys.get(act.id()).cloned().unwrap_or_else(|| act.default_combo())
}

const KEY_NAMES: [(&str, &str); 13] = [
    ("Left", "←"),
    ("Right", "→"),
    ("Up", "↑"),
    ("Down", "↓"),
    ("Space", "Espacio"),
    ("Delete", "Supr"),
    ("Backspace", "Retroceso"),
    ("Home", "Inicio"),
    ("End", "Fin"),
    ("PageUp", "RePág"),
    ("PageDown", "AvPág"),
    ("Escape", "Esc"),
    ("Plus", "+"),
];

pub fn label(combo: &Combo) -> String {
    if combo.key.is_empty() {
        return "Sin asignar".to_owned();
    }
    let name = match combo.key.as_str() {
        "Minus" => "−".to_owned(),
        "Equals" => "=".to_owned(),
        other => KEY_NAMES.iter().find(|(key, _)| *key == other).map_or_else(|| other.to_owned(), |(_, written)| (*written).to_owned()),
    };

    let mut text = String::new();
    for (pressed, prefix) in [(combo.ctrl, "Ctrl + "), (combo.shift, "Shift + "), (combo.alt, "Alt + ")] {
        if pressed {
            text.push_str(prefix);
        }
    }
    text + &name
}

pub fn short(keys: &Keys, act: Act) -> String {
    label(&binding(keys, act))
}

fn act_of(keys: &Keys, combo: &Combo) -> Option<&'static Bind> {
    BINDS.iter().find(|bind| binding(keys, bind.act) == *combo)
}

fn clipboard(ctx: &egui::Context, keys: &Keys, act: Act) -> bool {
    let combo = binding(keys, act);
    if !combo.ctrl {
        return false;
    }
    ctx.input(|input| {
        input.events.iter().any(|event| match event {
            egui::Event::Copy => combo.key == "C",
            egui::Event::Cut => combo.key == "X",
            egui::Event::Paste(_) => combo.key == "V",
            _ => false,
        })
    })
}

pub fn pressed(ctx: &egui::Context, keys: &Keys) -> Vec<Act> {
    let mut fired = Vec::new();
    for act in [Copy, Paste] {
        if clipboard(ctx, keys, act) {
            fired.push(act);
        }
    }
    ctx.input(|input| {
        for event in &input.events {
            let egui::Event::Key { key, pressed: true, repeat, modifiers, .. } = event else { continue };
            let combo = Combo::of(*key, *modifiers);

            let act = match act_of(keys, &combo) {
                Some(bind) => bind.act,
                None if combo.key == "Z" && combo.ctrl && combo.shift && !combo.alt => Redo,
                None => continue,
            };

            if !*repeat || row(act).hold {
                fired.push(act);
            }
        }
    });
    fired
}

pub fn capture(ctx: &egui::Context) -> Option<Option<Combo>> {
    ctx.input(|input| {
        input.events.iter().find_map(|event| match event {
            egui::Event::Key { key: egui::Key::Escape, pressed: true, .. } => Some(None),
            egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } => Some(Some(Combo::of(*key, *modifiers))),
            _ => None,
        })
    })
}

#[derive(Default)]
pub struct Editor {

    pub capturing: Option<Act>,

    pub note: Option<String>,
}

impl Editor {

    pub fn poll(&mut self, ctx: &egui::Context, keys: &mut Keys) -> bool {
        let Some(target) = self.capturing else { return false };
        let Some(picked) = capture(ctx) else { return false };
        self.capturing = None;
        self.note = None;
        let Some(combo) = picked else { return false };

        for bind in &BINDS {
            if bind.act != target && binding(keys, bind.act) == combo {
                keys.insert(bind.id.to_owned(), Combo::default());
                self.note = Some(format!("«{}» quedó sin tecla porque usaba {}.", bind.label, label(&combo)));
            }
        }

        if combo == target.default_combo() {
            keys.remove(target.id());
        } else {
            keys.insert(target.id().to_owned(), combo);
        }
        true
    }

    pub fn reset(&mut self, keys: &mut Keys) {
        keys.clear();
        self.capturing = None;
        self.note = Some("Se restablecieron los atajos originales.".to_owned());
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, keys: &Keys) {
        ui.columns(2, |columns| {
            self.column(&mut columns[0], &[Group::Play, Group::View], keys);
            self.column(&mut columns[1], &[Group::Edit, Group::File], keys);
        });
        if let Some(note) = &self.note {
            ui.label(RichText::new(note).size(12.5).color(MUTED));
        }
    }

    fn column(&mut self, ui: &mut egui::Ui, groups: &[Group], keys: &Keys) {
        for group in groups {
            ui.label(RichText::new(group.title()).family(bold()).size(13.5).color(TEXT));
            for bind in BINDS.iter().filter(|bind| bind.group == *group) {
                self.row_ui(ui, bind, keys);
            }
            ui.add_space(8.0);
        }
    }

    fn row_ui(&mut self, ui: &mut egui::Ui, bind: &Bind, keys: &Keys) {
        ui.horizontal(|ui| {
            ui.set_min_height(32.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let waiting = self.capturing == Some(bind.act);
                let text = if waiting { "Apretá una tecla…".to_owned() } else { short(keys, bind.act) };
                let kind = if waiting { Kind::Selected } else { Kind::Secondary };
                let button = button_fit(ui, None, &text, kind, egui::vec2(150.0, 30.0)).on_hover_text("Clic para cambiar · Esc cancela");
                if button.clicked() {
                    self.capturing = if waiting { None } else { Some(bind.act) };
                    self.note = None;
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(bind.label).color(MUTED)).truncate());
                });
            });
        });
    }
}
