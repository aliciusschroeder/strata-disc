//! Vector icons drawn on a 24-unit grid (Lucide-like line style).

use egui::{epaint::PathShape, epaint::PathStroke, pos2, Color32, Painter, Pos2, Rect, Shape, Stroke};
use std::f32::consts::{PI, TAU};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Folder,
    File,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Search,
    Refresh,
    Settings,
    Trash,
    Copy,
    External,
    Terminal,
    Info,
    Warning,
    Check,
    Sparkle,
    Drive,
    Disk,
    Penguin,
    Cloud,
    Link,
    Clock,
    Close,
    Broom,
    Layers,
    Dots,
    Shield,
    Plus,
    History,
    Package,
    Box,
    Download,
    Installer,
    Sidebar,
}

struct G<'a> {
    p: &'a Painter,
    r: Rect,
    s: f32,
    c: Color32,
    w: f32,
}

impl G<'_> {
    fn pt(&self, x: f32, y: f32) -> Pos2 {
        pos2(self.r.min.x + x * self.s, self.r.min.y + y * self.s)
    }
    fn stroke(&self) -> Stroke {
        Stroke::new(self.w, self.c)
    }
    fn line(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.pt(x, y)).collect();
        self.p.add(Shape::line(v, PathStroke::new(self.w, self.c)));
    }
    fn closed(&self, pts: &[(f32, f32)]) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.pt(x, y)).collect();
        self.p.add(Shape::closed_line(v, PathStroke::new(self.w, self.c)));
    }
    fn fill(&self, pts: &[(f32, f32)], col: Color32) {
        let v: Vec<Pos2> = pts.iter().map(|&(x, y)| self.pt(x, y)).collect();
        self.p.add(Shape::Path(PathShape::convex_polygon(v, col, Stroke::NONE)));
    }
    fn circle(&self, cx: f32, cy: f32, r: f32) {
        self.p.circle_stroke(self.pt(cx, cy), r * self.s, self.stroke());
    }
    fn dot(&self, cx: f32, cy: f32, r: f32) {
        self.p.circle_filled(self.pt(cx, cy), r * self.s, self.c);
    }
    fn dotc(&self, cx: f32, cy: f32, r: f32, c: Color32) {
        self.p.circle_filled(self.pt(cx, cy), r * self.s, c);
    }
    fn rrect(&self, x0: f32, y0: f32, x1: f32, y1: f32, rad: f32) {
        let r = Rect::from_min_max(self.pt(x0, y0), self.pt(x1, y1));
        self.p.rect_stroke(r, rad * self.s, self.stroke(), egui::StrokeKind::Middle);
    }
    fn arc(&self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> Vec<(f32, f32)> {
        let n = 24;
        (0..=n)
            .map(|i| {
                let a = a0 + (a1 - a0) * i as f32 / n as f32;
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect()
    }
}

/// Paints `icon` centered in `rect` (square area used).
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height());
    let r = Rect::from_center_size(rect.center(), egui::vec2(side, side));
    let s = side / 24.0;
    let w = (1.75 * s).max(1.15);
    let g = G { p, r, s, c: color, w };
    match icon {
        Icon::Folder => {
            g.line(&[(3.0, 18.0), (3.0, 6.5), (4.0, 5.5), (9.0, 5.5), (11.0, 7.5), (20.0, 7.5), (21.0, 8.5), (21.0, 18.0), (20.0, 19.0), (4.0, 19.0), (3.0, 18.0)]);
        }
        Icon::File => {
            g.line(&[(14.0, 3.0), (6.0, 3.0), (5.0, 4.0), (5.0, 20.0), (6.0, 21.0), (18.0, 21.0), (19.0, 20.0), (19.0, 8.0), (14.0, 3.0)]);
            g.line(&[(14.0, 3.0), (14.0, 8.0), (19.0, 8.0)]);
        }
        Icon::ChevronRight => g.line(&[(9.5, 6.0), (15.5, 12.0), (9.5, 18.0)]),
        Icon::ChevronDown => g.line(&[(6.0, 9.5), (12.0, 15.5), (18.0, 9.5)]),
        Icon::ChevronUp => g.line(&[(6.0, 14.5), (12.0, 8.5), (18.0, 14.5)]),
        Icon::ArrowLeft => {
            g.line(&[(19.0, 12.0), (5.0, 12.0)]);
            g.line(&[(11.0, 6.0), (5.0, 12.0), (11.0, 18.0)]);
        }
        Icon::ArrowRight => {
            g.line(&[(5.0, 12.0), (19.0, 12.0)]);
            g.line(&[(13.0, 6.0), (19.0, 12.0), (13.0, 18.0)]);
        }
        Icon::ArrowUp => {
            g.line(&[(12.0, 19.0), (12.0, 5.0)]);
            g.line(&[(6.0, 11.0), (12.0, 5.0), (18.0, 11.0)]);
        }
        Icon::Search => {
            g.circle(10.5, 10.5, 6.5);
            g.line(&[(15.5, 15.5), (20.5, 20.5)]);
        }
        Icon::Refresh => {
            let a = g.arc(12.0, 12.0, 7.5, -PI * 0.15, PI * 1.55);
            g.line(&a);
            let (ex, ey) = *a.first().unwrap();
            g.line(&[(ex - 0.5, ey - 4.5), (ex + 0.3, ey + 0.3), (ex + 4.6, ey - 1.0)]);
        }
        Icon::Settings => {
            let mut pts = Vec::new();
            for i in 0..32 {
                let a = i as f32 / 32.0 * TAU;
                let tooth = (i % 4) < 2;
                let rr = if tooth { 9.0 } else { 7.0 };
                pts.push((12.0 + rr * a.cos(), 12.0 + rr * a.sin()));
            }
            g.closed(&pts);
            g.circle(12.0, 12.0, 3.0);
        }
        Icon::Sidebar => {
            g.rrect(3.0, 4.5, 21.0, 19.5, 2.5);
            g.line(&[(15.0, 4.5), (15.0, 19.5)]);
        }
        Icon::Trash => {
            g.line(&[(4.0, 7.0), (20.0, 7.0)]);
            g.line(&[(9.0, 7.0), (9.5, 4.5), (14.5, 4.5), (15.0, 7.0)]);
            g.line(&[(6.0, 7.0), (7.0, 20.0), (17.0, 20.0), (18.0, 7.0)]);
            g.line(&[(10.0, 11.0), (10.0, 16.5)]);
            g.line(&[(14.0, 11.0), (14.0, 16.5)]);
        }
        Icon::Copy => {
            g.rrect(8.5, 8.5, 20.0, 20.0, 2.0);
            g.line(&[(15.5, 4.0), (6.0, 4.0), (4.0, 6.0), (4.0, 15.5)]);
        }
        Icon::External => {
            g.line(&[(14.0, 4.0), (20.0, 4.0), (20.0, 10.0)]);
            g.line(&[(20.0, 4.0), (11.0, 13.0)]);
            g.line(&[(18.0, 14.0), (18.0, 19.0), (17.0, 20.0), (5.0, 20.0), (4.0, 19.0), (4.0, 7.0), (5.0, 6.0), (10.0, 6.0)]);
        }
        Icon::Terminal => {
            g.rrect(3.0, 4.5, 21.0, 19.5, 2.0);
            g.line(&[(7.0, 9.5), (10.0, 12.0), (7.0, 14.5)]);
            g.line(&[(12.0, 15.0), (17.0, 15.0)]);
        }
        Icon::Info => {
            g.circle(12.0, 12.0, 9.0);
            g.line(&[(12.0, 11.0), (12.0, 16.5)]);
            g.dot(12.0, 7.8, 1.1);
        }
        Icon::Warning => {
            g.closed(&[(12.0, 3.5), (21.5, 20.0), (2.5, 20.0)]);
            g.line(&[(12.0, 9.5), (12.0, 14.0)]);
            g.dot(12.0, 17.0, 1.1);
        }
        Icon::Check => g.line(&[(5.0, 12.5), (10.0, 17.0), (19.0, 7.0)]),
        Icon::Sparkle => {
            let star = |cx: f32, cy: f32, r: f32| {
                let k = r * 0.28;
                vec![(cx, cy - r), (cx + k, cy - k), (cx + r, cy), (cx + k, cy + k), (cx, cy + r), (cx - k, cy + k), (cx - r, cy), (cx - k, cy - k)]
            };
            let a = star(10.0, 13.0, 7.5);
            g.fill(&[a[0], a[1], a[7]], color);
            for i in 0..4 {
                let j = i * 2;
                g.fill(&[a[j], a[(j + 1) % 8], (10.0, 13.0), a[(j + 7) % 8]], color);
            }
            let b = star(18.5, 5.5, 3.2);
            for i in 0..4 {
                let j = i * 2;
                g.fill(&[b[j], b[(j + 1) % 8], (18.5, 5.5), b[(j + 7) % 8]], color);
            }
        }
        Icon::Drive => {
            g.rrect(3.0, 6.5, 21.0, 17.5, 2.5);
            g.line(&[(3.0, 13.0), (21.0, 13.0)]);
            g.dot(17.3, 15.2, 1.0);
            g.dot(14.3, 15.2, 1.0);
        }
        Icon::Disk => {
            let top = g.arc(12.0, 6.5, 7.5, 0.0, TAU);
            let flat: Vec<(f32, f32)> = top.iter().map(|&(x, y)| (x, 6.5 + (y - 6.5) * 0.36)).collect();
            g.line(&flat);
            g.line(&[(4.5, 6.5), (4.5, 17.5)]);
            g.line(&[(19.5, 6.5), (19.5, 17.5)]);
            let bot: Vec<(f32, f32)> = g.arc(12.0, 17.5, 7.5, 0.0, PI).iter().map(|&(x, y)| (x, 17.5 + (y - 17.5) * 0.36)).collect();
            g.line(&bot);
            let mid: Vec<(f32, f32)> = g.arc(12.0, 12.0, 7.5, 0.0, PI).iter().map(|&(x, y)| (x, 12.0 + (y - 12.0) * 0.36)).collect();
            g.line(&mid);
        }
        Icon::Penguin => {
            let body = Color32::from_rgb(0x2B, 0x2D, 0x33);
            let belly = Color32::from_rgb(0xF4, 0xF4, 0xF2);
            let orange = Color32::from_rgb(0xF5, 0xA5, 0x24);
            let ell = |cx: f32, cy: f32, rx: f32, ry: f32| -> Vec<(f32, f32)> {
                (0..28)
                    .map(|i| {
                        let a = i as f32 / 28.0 * TAU;
                        (cx + rx * a.cos(), cy + ry * a.sin())
                    })
                    .collect()
            };
            g.fill(&ell(12.0, 13.0, 7.0, 9.0), body);
            g.fill(&ell(12.0, 15.0, 4.6, 6.2), belly);
            g.dotc(9.7, 8.4, 1.5, belly);
            g.dotc(14.3, 8.4, 1.5, belly);
            g.dotc(9.9, 8.6, 0.7, body);
            g.dotc(14.1, 8.6, 0.7, body);
            g.fill(&[(10.4, 10.3), (13.6, 10.3), (12.0, 12.4)], orange);
            g.fill(&ell(8.6, 21.6, 2.6, 1.2), orange);
            g.fill(&ell(15.4, 21.6, 2.6, 1.2), orange);
        }
        Icon::Cloud => {
            let mut pts = g.arc(8.0, 14.5, 4.5, PI * 0.5, PI * 1.5);
            pts.extend(g.arc(12.5, 10.5, 5.5, PI * 1.1, PI * 1.95));
            pts.extend(g.arc(17.0, 14.0, 4.0, PI * 1.5, PI * 2.5));
            pts.push((8.0, 19.0));
            g.closed(&pts);
        }
        Icon::Link => {
            let capsule = |cx: f32, cy: f32| -> Vec<(f32, f32)> {
                let mut v = Vec::new();
                let rot = -PI / 4.0;
                let (sn, cs) = rot.sin_cos();
                for i in 0..=12 {
                    let a = PI * 0.5 + PI * i as f32 / 12.0;
                    v.push((-3.5 + 3.0 * a.cos(), 3.0 * a.sin()));
                }
                for i in 0..=12 {
                    let a = -PI * 0.5 + PI * i as f32 / 12.0;
                    v.push((3.5 + 3.0 * a.cos(), 3.0 * a.sin()));
                }
                v.into_iter().map(|(x, y)| (cx + x * cs - y * sn, cy + x * sn + y * cs)).collect()
            };
            g.closed(&capsule(9.0, 15.0));
            g.closed(&capsule(15.0, 9.0));
        }
        Icon::Clock => {
            g.circle(12.0, 12.0, 9.0);
            g.line(&[(12.0, 7.0), (12.0, 12.0), (15.5, 14.0)]);
        }
        Icon::History => {
            let a = g.arc(12.0, 12.0, 8.5, PI * 0.95, PI * 2.85);
            g.line(&a);
            g.line(&[(3.2, 8.5), (3.5, 12.5), (7.3, 11.0)]);
            g.line(&[(12.0, 7.5), (12.0, 12.0), (15.0, 13.8)]);
        }
        Icon::Close => {
            g.line(&[(6.0, 6.0), (18.0, 18.0)]);
            g.line(&[(18.0, 6.0), (6.0, 18.0)]);
        }
        Icon::Broom => {
            g.line(&[(19.0, 3.5), (12.0, 11.5)]);
            g.closed(&[(9.0, 10.0), (14.5, 14.5), (11.0, 21.0), (3.0, 16.5)]);
            g.line(&[(7.5, 18.8), (10.0, 14.2)]);
        }
        Icon::Layers => {
            g.closed(&[(12.0, 3.5), (21.0, 8.0), (12.0, 12.5), (3.0, 8.0)]);
            g.line(&[(3.0, 12.0), (12.0, 16.5), (21.0, 12.0)]);
            g.line(&[(3.0, 16.0), (12.0, 20.5), (21.0, 16.0)]);
        }
        Icon::Dots => {
            g.dot(5.5, 12.0, 1.6);
            g.dot(12.0, 12.0, 1.6);
            g.dot(18.5, 12.0, 1.6);
        }
        Icon::Shield => {
            g.closed(&[(12.0, 3.0), (19.5, 6.0), (19.0, 12.5), (16.0, 17.5), (12.0, 21.0), (8.0, 17.5), (5.0, 12.5), (4.5, 6.0)]);
        }
        Icon::Plus => {
            g.line(&[(12.0, 5.0), (12.0, 19.0)]);
            g.line(&[(5.0, 12.0), (19.0, 12.0)]);
        }
        Icon::Package => {
            g.closed(&[(12.0, 2.8), (20.5, 7.4), (20.5, 16.6), (12.0, 21.2), (3.5, 16.6), (3.5, 7.4)]);
            g.line(&[(3.5, 7.4), (12.0, 12.0), (20.5, 7.4)]);
            g.line(&[(12.0, 12.0), (12.0, 21.2)]);
        }
        Icon::Box => {
            g.rrect(4.0, 4.0, 20.0, 20.0, 3.0);
        }
        Icon::Download => {
            g.line(&[(12.0, 4.0), (12.0, 15.0)]);
            g.line(&[(7.5, 10.5), (12.0, 15.0), (16.5, 10.5)]);
            g.line(&[(5.0, 19.5), (19.0, 19.5)]);
        }
        Icon::Installer => {
            // an arrow into an open box
            g.line(&[(12.0, 3.0), (12.0, 13.0)]);
            g.line(&[(8.5, 9.5), (12.0, 13.0), (15.5, 9.5)]);
            g.line(&[(7.5, 10.5), (4.0, 10.5), (4.0, 19.5), (5.0, 20.5), (19.0, 20.5), (20.0, 19.5), (20.0, 10.5), (16.5, 10.5)]);
        }
    }
}

/// Filled folder glyph in Windows 11 style (yellow), used in tree rows.
pub fn folder_filled(p: &Painter, rect: Rect, front: Color32, back: Color32) {
    let side = rect.width().min(rect.height());
    let r = Rect::from_center_size(rect.center(), egui::vec2(side, side));
    let s = side / 24.0;
    let pt = |x: f32, y: f32| pos2(r.min.x + x * s, r.min.y + y * s);
    let back_r = Rect::from_min_max(pt(2.0, 4.5), pt(22.0, 19.5));
    p.rect_filled(back_r, 2.0 * s, back);
    let tab = Rect::from_min_max(pt(2.0, 3.5), pt(10.0, 7.0));
    p.rect_filled(tab, 1.5 * s, back);
    let front_r = Rect::from_min_max(pt(2.0, 7.5), pt(22.0, 20.0));
    p.rect_filled(front_r, 2.0 * s, front);
}

/// Small rounded document glyph tinted with a category color.
pub fn file_filled(p: &Painter, rect: Rect, color: Color32, paper: Color32) {
    let side = rect.width().min(rect.height());
    let r = Rect::from_center_size(rect.center(), egui::vec2(side, side));
    let s = side / 24.0;
    let pt = |x: f32, y: f32| pos2(r.min.x + x * s, r.min.y + y * s);
    let body = Rect::from_min_max(pt(5.0, 2.5), pt(19.0, 21.5));
    p.rect_filled(body, 2.0 * s, paper);
    p.rect_stroke(body, 2.0 * s, Stroke::new(1.0, crate::theme::with_alpha(color, 0.55)), egui::StrokeKind::Inside);
    let band = Rect::from_min_max(pt(5.0, 14.5), pt(19.0, 21.5));
    p.rect_filled(band, egui::CornerRadius { nw: 0, ne: 0, sw: (2.0 * s) as u8, se: (2.0 * s) as u8 }, color);
}

/// Animated spinner arc.
pub fn spinner(p: &Painter, rect: Rect, color: Color32, t: f64) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.38;
    let start = (t * 5.0) as f32 % TAU;
    let n = 20;
    let pts: Vec<Pos2> = (0..=n)
        .map(|i| {
            let a = start + (i as f32 / n as f32) * PI * 1.4;
            pos2(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect();
    p.add(Shape::line(pts, PathStroke::new((r * 0.28).max(1.5), color)));
}
