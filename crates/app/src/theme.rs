//! Colors, fonts and egui style.

use crate::treemap::ColorMode;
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

/// Relative luminance (WCAG) of an sRGB colour.
pub fn luminance(c: Color32) -> f32 {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    let lin = |c: u8| {
        let c = c as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// Contrast ratio (WCAG) of two colours, 1..=21.
pub fn contrast(a: Color32, b: Color32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Text color readable on `bg` (relative luminance threshold).
pub fn on_color(bg: Color32) -> Color32 {
    if luminance(bg) > 0.36 {
        Color32::from_rgb(0x0B, 0x0B, 0x0E)
    } else {
        Color32::WHITE
    }
}

/// Of `dark` ink and white, the one that reads best on `bg`, and its contrast.
pub fn ink_on(bg: Color32, dark: Color32) -> (Color32, f32) {
    let (d, w) = (contrast(bg, dark), contrast(bg, Color32::WHITE));
    if d >= w {
        (dark, d)
    } else {
        (Color32::WHITE, w)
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
                treemap_bg: Color32::from_rgb(0xE8, 0xEA, 0xEF),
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

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// Light and dark area fill, and the stronger mark colour, per file category
/// (same hues; marks stay readable as small icons and bars on any background).
/// Dark fills of colours are light enough that dark ink reads on all their
/// tiles at 5.5:1 or more, the greys dark enough for white.
fn kind_hues(k: Kind) -> (u32, u32, u32) {
    match k {
        Kind::Binary => (0x6DABDF, 0x66ABE4, 0x3093DB),
        Kind::DiskImage => (0x928CCA, 0xA49CE7, 0x7D70CE),
        Kind::Archive => (0xF29A88, 0xE38F7E, 0xE6715B),
        Kind::Image => (0xECCE83, 0xCCAE63, 0xDFB127),
        Kind::Video => (0xF3AC75, 0xD89764, 0xE2832D),
        Kind::Model => (0xCF88C8, 0xD58DCE, 0xC360BC),
        Kind::Code => (0x84D1AF, 0x6BB797, 0x2DC08E),
        Kind::Data => (0x91D4E2, 0x72B4C1, 0x3AB7CD),
        Kind::Database => (0x6EBFB9, 0x5CB3AE, 0x00A9A2),
        Kind::Document => (0xC5DBA1, 0xA2B77F, 0x98B958),
        Kind::Installer => (0xEBA0A8, 0xDD9098, 0xDE667A),
        Kind::Audio => (0xEAACC6, 0xD193AE, 0xD871A1),
        Kind::Font => (0xB6C3EC, 0x97A3D0, 0x7B8DD6),
        Kind::Log => (0xB6C6D7, 0x4E6280, 0x7A8FA4),
        Kind::System => (0xA8AFB8, 0x434A55, 0x737B86),
        Kind::Other => (0xD8DBE0, 0x616368, 0x83868C),
    }
}

/// Small marks per file category: tree icons, size bars.
pub fn kind_color(k: Kind) -> Color32 {
    hex(kind_hues(k).2)
}

/// Areas per file category: treemap tiles, legend swatches, type bars.
pub fn kind_fill(k: Kind, dark: bool) -> Color32 {
    let (l, d, _) = kind_hues(k);
    hex(if dark { d } else { l })
}

/// Thin bars per file category: the area fill, the mark colour in the light
/// theme where the pastel would fade into white and for the greys in the
/// dark one, where the fill would fade into the surface.
pub fn kind_mark(k: Kind, dark: bool) -> Color32 {
    if dark && !matches!(k, Kind::Other | Kind::System | Kind::Log) {
        kind_fill(k, dark)
    } else {
        kind_color(k)
    }
}

/// Areas per age bucket (`tree::age_bucket`): recent data strong blue,
/// paler and greyer each step up to a year (lightness carries the steps in
/// both themes), old data sand to orange, unknown neutral.
pub fn age_fill(bucket: u8, dark: bool) -> Color32 {
    let (l, d) = match bucket {
        0 => (0x538CE0, 0x5897E9),
        1 => (0x6DADEA, 0x71AFE8),
        2 => (0x90C9EF, 0x93C5E6),
        3 => (0xB9DEEE, 0xB8D7E5),
        4 => (0xF1E0B4, 0xBCA978),
        5 => (0xEFB87C, 0xD59955),
        _ => (0xD8DBE0, 0x616368),
    };
    hex(if dark { d } else { l })
}

/// Small marks per age bucket (dots, thin bars): the area fill, deeper in
/// the light theme where the pastel would fade into white.
pub fn age_mark(bucket: u8, dark: bool) -> Color32 {
    if dark {
        return if bucket <= 5 { age_fill(bucket, dark) } else { hex(0x83868C) };
    }
    hex(match bucket {
        0 => 0x3F78D2,
        1 => 0x3A8FD8,
        2 => 0x3FA2D6,
        3 => 0x55A9C9,
        4 => 0xC9A13E,
        5 => 0xDB8429,
        _ => 0x8A9099,
    })
}

/// Areas per Cleanup class (`strata_core::treemap::class`). Excluded is a
/// slate neutral one step from Not flagged, so both read as "leave it".
pub fn cleanup_fill(class: u8, dark: bool) -> Color32 {
    use strata_core::treemap::class as c;
    let (l, d) = match class {
        c::SAFE => (0x65C67D, 0x5BB772),
        c::REBUILD => (0x64A6E9, 0x65A9EF),
        c::REVIEW => (0xF3AE58, 0xD8994C),
        c::INFO => (0xCAADE1, 0xB899D1),
        c::EXCLUDED => (0xC1CBDD, 0x525B6C),
        _ => (0xE6E8EA, 0x3E4042),
    };
    hex(if dark { d } else { l })
}

/// Small marks per Cleanup class (card bars and swatches): the area fill,
/// deeper in the light theme; the neutral ones a step off any surface.
pub fn cleanup_mark(class: u8, dark: bool) -> Color32 {
    use strata_core::treemap::class as c;
    let (l, d) = match class {
        c::SAFE => (0x3FAE5C, 0x5BB772),
        c::REBUILD => (0x3B8EDB, 0x65A9EF),
        c::REVIEW => (0xE08A1E, 0xD8994C),
        c::INFO => (0xA57DC6, 0xB899D1),
        c::EXCLUDED => (0x8794AB, 0x7D889C),
        _ => (0xA9AEB5, 0x6B6F75),
    };
    hex(if dark { d } else { l })
}

/// Edge of a small swatch in an area fill, so a pale one still shows on a
/// light surface.
pub fn swatch_edge(fill: Color32, pal: &Pal) -> Stroke {
    if pal.dark {
        Stroke::new(1.0, with_alpha(pal.text, 0.10))
    } else {
        Stroke::new(1.0, mix(fill, MapPal::new(pal).ink, 0.25))
    }
}

/// Area fill of a class in a treemap colouring.
pub fn lens_fill(mode: ColorMode, class: u8, dark: bool) -> Color32 {
    if class == strata_core::treemap::NO_CLASS {
        return kind_fill(Kind::Other, dark);
    }
    match mode {
        ColorMode::Type => kind_fill(Kind::from_u8(class), dark),
        ColorMode::Age => age_fill(class, dark),
        ColorMode::Cleanup => cleanup_fill(class, dark),
    }
}

/// Small-mark colour of a class in a treemap colouring (bars, swatches on
/// a card), readable on any surface where the area fill may not be.
pub fn lens_mark(mode: ColorMode, class: u8, dark: bool) -> Color32 {
    if class == strata_core::treemap::NO_CLASS {
        return kind_mark(Kind::Other, dark);
    }
    match mode {
        ColorMode::Type => kind_mark(Kind::from_u8(class), dark),
        ColorMode::Age => age_mark(class, dark),
        ColorMode::Cleanup => cleanup_mark(class, dark),
    }
}

/// Name of a class in a treemap colouring.
pub fn lens_label(mode: ColorMode, class: u8) -> &'static str {
    use strata_core::treemap::class as c;
    match mode {
        ColorMode::Type => Kind::from_u8(class).label(),
        ColorMode::Age => crate::treemap::AGE_LABELS.get(class as usize).copied().unwrap_or("Unknown"),
        ColorMode::Cleanup => match class {
            c::SAFE => Safety::Safe.label(),
            c::REBUILD => Safety::Rebuild.label(),
            c::REVIEW => Safety::Review.label(),
            c::INFO => Safety::Info.label(),
            c::EXCLUDED => "Excluded",
            _ => "Not flagged",
        },
    }
}

/// Surfaces of the treemap in the current theme.
#[derive(Clone, Copy, Debug)]
pub struct MapPal {
    pub dark: bool,
    /// Around the map.
    pub bg: Color32,
    /// The rounded field the map sits in.
    pub well: Color32,
    /// Top-level folder boxes, and their edge.
    pub panel: Color32,
    pub line: Color32,
    /// Rings, dots and the shading of nested boxes.
    pub ink: Color32,
    /// Dark text on tiles (white is the other choice, see `ink_on`).
    pub text_dark: Color32,
    /// Free and unaccounted space stripes, and the dashed edge of the latter.
    pub hatch: [Color32; 2],
    pub hatch_line: Color32,
}

impl MapPal {
    pub fn new(pal: &Pal) -> MapPal {
        if pal.dark {
            MapPal {
                dark: true,
                bg: pal.bg,
                well: pal.treemap_bg,
                panel: hex(0x222226),
                line: hex(0x2E2F34),
                ink: hex(0xF2F4F7),
                text_dark: hex(0x101318),
                hatch: [hex(0x2A2C30), hex(0x1C1D20)],
                hatch_line: hex(0x3A414D),
            }
        } else {
            MapPal {
                dark: false,
                bg: pal.bg,
                well: pal.treemap_bg,
                panel: hex(0xFFFFFF),
                line: hex(0xDFE2E7),
                ink: hex(0x18202E),
                text_dark: hex(0x18202E),
                hatch: [hex(0xE1E4EA), hex(0xEDEFF3)],
                hatch_line: hex(0xB9C0CC),
            }
        }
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
