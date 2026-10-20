//! Colors, fonts and egui style.

use egui::epaint::text::VariationCoords;
use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Margin, Stroke, TextStyle};
use std::sync::Arc;
use strata_core::insights::Safety;
use strata_core::kind::Kind;

#[derive(Clone, Copy, Debug)]
pub struct Pal {
    pub dark: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub card: Color32,
    pub card_hover: Color32,
    pub raised: Color32,
    pub border: Color32,
    pub border_soft: Color32,
    pub text: Color32,
    pub text2: Color32,
    pub text3: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub accent_soft: Color32,
    pub hover: Color32,
    pub safe: Color32,
    pub rebuild: Color32,
    pub review: Color32,
    pub info: Color32,
    pub danger: Color32,
    pub bar_bg: Color32,
    pub folder: Color32,
    pub folder_back: Color32,
    pub treemap_bg: Color32,
}

pub fn with_alpha(c: Color32, a: f32) -> Color32 {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(r, g, b, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let [ar, ag, ab, aa] = a.to_srgba_unmultiplied();
    let [br, bg, bb, ba] = b.to_srgba_unmultiplied();
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(l(ar, br), l(ag, bg), l(ab, bb), l(aa, ba))
}

/// Text color readable on `bg` (relative luminance threshold).
pub fn on_color(bg: Color32) -> Color32 {
    let [r, g, b, _] = bg.to_srgba_unmultiplied();
    let lin = |c: u8| {
        let c = c as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let l = 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
    if l > 0.36 {
        Color32::from_rgb(0x0B, 0x0B, 0x0E)
    } else {
        Color32::WHITE
    }
}

impl Pal {
    pub fn new(dark: bool, accent: Option<Color32>) -> Pal {
        if dark {
            let accent = accent.map(|a| mix(a, Color32::WHITE, 0.35)).unwrap_or(Color32::from_rgb(0x60, 0xCD, 0xFF));
            Pal {
                dark,
                bg: Color32::from_rgb(0x1C, 0x1C, 0x1E),
                panel: Color32::from_rgb(0x20, 0x20, 0x23),
                card: Color32::from_rgb(0x2A, 0x2A, 0x2E),
                card_hover: Color32::from_rgb(0x31, 0x31, 0x36),
                raised: Color32::from_rgb(0x2C, 0x2C, 0x31),
                border: Color32::from_rgb(0x3A, 0x3A, 0x40),
                border_soft: Color32::from_rgb(0x2E, 0x2E, 0x33),
                text: Color32::from_rgb(0xF2, 0xF2, 0xF4),
                text2: Color32::from_rgb(0xC2, 0xC3, 0xC9),
                text3: Color32::from_rgb(0x8C, 0x8D, 0x96),
                accent,
                accent_text: on_color(accent),
                accent_soft: with_alpha(accent, 0.20),
                hover: Color32::from_rgba_unmultiplied(255, 255, 255, 12),
                safe: Color32::from_rgb(0x6C, 0xCB, 0x5F),
                rebuild: Color32::from_rgb(0x4C, 0xB8, 0xF0),
                review: Color32::from_rgb(0xF5, 0xB9, 0x4C),
                info: Color32::from_rgb(0x9E, 0xA3, 0xB0),
                danger: Color32::from_rgb(0xFF, 0x7B, 0x72),
                bar_bg: Color32::from_rgba_unmultiplied(255, 255, 255, 14),
                folder: Color32::from_rgb(0xF4, 0xC1, 0x4E),
                folder_back: Color32::from_rgb(0xD8, 0x9E, 0x2C),
                treemap_bg: Color32::from_rgb(0x15, 0x15, 0x17),
            }
        } else {
            let accent = accent.map(|a| mix(a, Color32::BLACK, 0.12)).unwrap_or(Color32::from_rgb(0x00, 0x5F, 0xB8));
            Pal {
                dark,
                bg: Color32::from_rgb(0xF3, 0xF3, 0xF5),
                panel: Color32::from_rgb(0xF9, 0xF9, 0xFB),
                card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                card_hover: Color32::from_rgb(0xF6, 0xF7, 0xFA),
                raised: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                border: Color32::from_rgb(0xDE, 0xDF, 0xE4),
                border_soft: Color32::from_rgb(0xEA, 0xEB, 0xEF),
                text: Color32::from_rgb(0x1A, 0x1A, 0x1E),
                text2: Color32::from_rgb(0x4A, 0x4B, 0x53),
                text3: Color32::from_rgb(0x80, 0x81, 0x8A),
                accent,
                accent_text: on_color(accent),
                accent_soft: with_alpha(accent, 0.13),
                hover: Color32::from_rgba_unmultiplied(0, 0, 0, 10),
                safe: Color32::from_rgb(0x10, 0x7C, 0x10),
                rebuild: Color32::from_rgb(0x00, 0x6C, 0xBE),
                review: Color32::from_rgb(0xB8, 0x6E, 0x00),
                info: Color32::from_rgb(0x6A, 0x6F, 0x7A),
                danger: Color32::from_rgb(0xC4, 0x2B, 0x1C),
                bar_bg: Color32::from_rgba_unmultiplied(0, 0, 0, 12),
                folder: Color32::from_rgb(0xF6, 0xC4, 0x4F),
                folder_back: Color32::from_rgb(0xE0, 0xA6, 0x30),
                treemap_bg: Color32::from_rgb(0xE6, 0xE7, 0xEB),
            }
        }
    }

    pub fn safety(&self, s: Safety) -> Color32 {
        match s {
            Safety::Safe => self.safe,
            Safety::Rebuild => self.rebuild,
            Safety::Review => self.review,
            Safety::Info => self.info,
        }
    }
}

/// Treemap / legend colors per file category.
pub fn kind_color(k: Kind) -> Color32 {
    match k {
        Kind::Video => Color32::from_rgb(0xE8, 0x74, 0x3B),
        Kind::Image => Color32::from_rgb(0xF2, 0xC1, 0x4E),
        Kind::Audio => Color32::from_rgb(0xC7, 0x7D, 0xFF),
        Kind::Archive => Color32::from_rgb(0xE8, 0x5D, 0x75),
        Kind::Installer => Color32::from_rgb(0xF0, 0x8A, 0x5D),
        Kind::DiskImage => Color32::from_rgb(0x4D, 0x96, 0xFF),
        Kind::Model => Color32::from_rgb(0x9B, 0x5D, 0xE5),
        Kind::Code => Color32::from_rgb(0x3D, 0xDC, 0x97),
        Kind::Binary => Color32::from_rgb(0x2E, 0xC4, 0xB6),
        Kind::Document => Color32::from_rgb(0xFF, 0x9F, 0x1C),
        Kind::Data => Color32::from_rgb(0x00, 0xBB, 0xF9),
        Kind::Database => Color32::from_rgb(0x53, 0x90, 0xD9),
        Kind::Log => Color32::from_rgb(0x8D, 0x99, 0xAE),
        Kind::Font => Color32::from_rgb(0xB8, 0xC0, 0xFF),
        Kind::System => Color32::from_rgb(0x6C, 0x75, 0x7D),
        Kind::Other => Color32::from_rgb(0xA5, 0xA5, 0x8D),
    }
}

pub const SEMI: &str = "semi";

fn semi() -> FontFamily {
    FontFamily::Name(SEMI.into())
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn font_semi(size: f32) -> FontId {
    FontId::new(size, semi())
}

pub fn font_mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

/// Which UI font got loaded, for diagnostics.
#[derive(Clone, Debug, Default)]
pub struct FontReport {
    pub ui: String,
    pub mono: String,
    pub fallbacks: Vec<String>,
}

fn map_font(path: &std::path::Path) -> Option<egui::epaint::text::Blob> {
    let f = std::fs::File::open(path).ok()?;
    let m = unsafe { memmap2::Mmap::map(&f) }.ok()?;
    Some(Arc::new(m))
}

fn fonts_dir() -> Option<std::path::PathBuf> {
    let win = std::env::var_os("WINDIR").or_else(|| std::env::var_os("SystemRoot"))?;
    let p = std::path::PathBuf::from(win).join("Fonts");
    p.is_dir().then_some(p)
}

pub fn install_fonts(ctx: &egui::Context) -> FontReport {
    let mut defs = FontDefinitions::default();
    let mut rep = FontReport::default();
    let default_prop = defs.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let default_mono = defs.families.get(&FontFamily::Monospace).cloned().unwrap_or_default();
    let mut prop: Vec<String> = Vec::new();
    let mut semi_list: Vec<String> = Vec::new();
    let mut mono: Vec<String> = Vec::new();
    let dir = fonts_dir();
    let add = |defs: &mut FontDefinitions, name: &str, data: FontData| {
        defs.font_data.insert(name.to_string(), Arc::new(data));
    };
    if let Some(d) = &dir {
        let var = d.join("SegUIVar.ttf");
        if let Some(b) = map_font(&var) {
            let tw = |w: f32| FontTweak { coords: VariationCoords::new([(b"wght", w), (b"opsz", 10.5)]), ..Default::default() };
            add(&mut defs, "segoe-var", FontData::from_blob(b.clone(), 0).tweak(tw(400.0)));
            add(&mut defs, "segoe-var-semi", FontData::from_blob(b, 0).tweak(tw(600.0)));
            prop.push("segoe-var".into());
            semi_list.push("segoe-var-semi".into());
            rep.ui = "Segoe UI Variable".into();
        } else if let (Some(r), Some(s)) = (map_font(&d.join("segoeui.ttf")), map_font(&d.join("seguisb.ttf"))) {
            add(&mut defs, "segoe", FontData::from_blob(r, 0));
            add(&mut defs, "segoe-semi", FontData::from_blob(s, 0));
            prop.push("segoe".into());
            semi_list.push("segoe-semi".into());
            rep.ui = "Segoe UI".into();
        }
        for (file, name) in [("CascadiaMono.ttf", "cascadia"), ("CascadiaCode.ttf", "cascadia"), ("consola.ttf", "consolas")] {
            if mono.is_empty() {
                if let Some(b) = map_font(&d.join(file)) {
                    add(&mut defs, name, FontData::from_blob(b, 0));
                    mono.push(name.into());
                    rep.mono = name.into();
                }
            }
        }
        // Coverage fallbacks: symbols, then CJK (memory-mapped, so cheap).
        for (file, name, idx) in
            [("seguisym.ttf", "segoe-symbol", 0u32), ("msyh.ttc", "yahei", 0), ("YuGothM.ttc", "yugoth", 0), ("malgun.ttf", "malgun", 0), ("Nirmala.ttc", "nirmala", 0)]
        {
            if let Some(b) = map_font(&d.join(file)) {
                add(&mut defs, name, FontData::from_blob(b, idx));
                rep.fallbacks.push(name.into());
            }
        }
    }
    if prop.is_empty() {
        add(&mut defs, "inter", FontData::from_static(include_bytes!("../assets/Inter-Regular.otf")));
        add(&mut defs, "inter-semi", FontData::from_static(include_bytes!("../assets/Inter-SemiBold.otf")));
        prop.push("inter".into());
        semi_list.push("inter-semi".into());
        rep.ui = "Inter (embedded)".into();
    }
    let fallbacks = rep.fallbacks.clone();
    let mut p = prop.clone();
    p.extend(fallbacks.iter().cloned());
    p.extend(default_prop.iter().cloned());
    let mut s = semi_list.clone();
    s.extend(prop.iter().cloned());
    s.extend(fallbacks.iter().cloned());
    s.extend(default_prop.iter().cloned());
    let mut m = mono.clone();
    m.extend(default_mono.iter().cloned());
    m.extend(fallbacks.iter().cloned());
    defs.families.insert(FontFamily::Proportional, p);
    defs.families.insert(semi(), s);
    defs.families.insert(FontFamily::Monospace, m);
    if rep.mono.is_empty() {
        rep.mono = "egui default".into();
    }
    ctx.set_fonts(defs);
    rep
}

pub fn apply_style(ctx: &egui::Context, pal: &Pal) {
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, font(11.5)),
            (TextStyle::Body, font(13.5)),
            (TextStyle::Button, font(13.5)),
            (TextStyle::Heading, font_semi(20.0)),
            (TextStyle::Monospace, font_mono(12.5)),
        ]
        .into();
        let sp = &mut style.spacing;
        sp.item_spacing = egui::vec2(8.0, 6.0);
        sp.button_padding = egui::vec2(12.0, 5.0);
        sp.interact_size = egui::vec2(28.0, 28.0);
        sp.menu_margin = Margin::same(6);
        sp.window_margin = Margin::same(12);
        sp.scroll.bar_width = 8.0;
        sp.scroll.floating = true;
        sp.icon_width = 16.0;
        sp.icon_spacing = 6.0;
        let v = &mut style.visuals;
        *v = if pal.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        v.panel_fill = pal.bg;
        v.window_fill = pal.raised;
        v.window_stroke = Stroke::new(1.0, pal.border);
        v.window_corner_radius = CornerRadius::same(10);
        v.menu_corner_radius = CornerRadius::same(8);
        v.extreme_bg_color = if pal.dark { Color32::from_rgb(0x17, 0x17, 0x1A) } else { Color32::WHITE };
        v.faint_bg_color = pal.card;
        v.code_bg_color = pal.card;
        v.selection.bg_fill = pal.accent_soft;
        v.selection.stroke = Stroke::new(1.0, pal.accent);
        v.hyperlink_color = pal.accent;
        v.override_text_color = Some(pal.text);
        v.window_shadow = egui::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(if pal.dark { 120 } else { 40 }) };
        v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if pal.dark { 110 } else { 36 }) };
        let r = CornerRadius::same(6);
        for (w, fill, stroke) in [
            (&mut v.widgets.noninteractive, pal.card, pal.border_soft),
            (&mut v.widgets.inactive, pal.card, pal.border),
            (&mut v.widgets.hovered, pal.card_hover, pal.border),
            (&mut v.widgets.active, pal.card_hover, pal.accent),
            (&mut v.widgets.open, pal.card_hover, pal.border),
        ] {
            w.corner_radius = r;
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, stroke);
            w.fg_stroke = Stroke::new(1.0, pal.text);
            w.expansion = 0.0;
        }
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text2);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.border_soft);
        v.striped = false;
        v.indent_has_left_vline = false;
    });
}

/// Windows accent color (DWM), if available.
pub fn system_accent() -> Option<Color32> {
    crate::platform::accent_color()
}
