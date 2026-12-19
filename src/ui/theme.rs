//! Farbschemata. "Nachtrot" färbt die gesamte Oberfläche kurz vor dem Zeichnen auf reines Rot
//! um: jede Form, jeden Text, jedes Icon und über die Vertexfarbe auch Bilder (Live-Ansicht,
//! PSF-Karten). Dafür reicht ein egui-Plugin; feste Farben im Code bleiben unverändert und
//! werden nur nach ihrer Helligkeit abgebildet, Unterschiede (Warnung, Fehler) bleiben als
//! Helligkeitsstufen sichtbar.

use eframe::egui;
use egui::epaint::{ClippedShape, ColorMode, Mesh, PathStroke, Shape, Stroke};
use egui::{Color32, FullOutput};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UiTheme {
    /// Dunkles Observatoriums-Schema (Standard)
    #[default]
    Dark,
    /// Alles in tiefem Rot, für die Nacht am Teleskop
    NightRed,
}

static NIGHT_RED: AtomicBool = AtomicBool::new(false);

/// Helligkeit der Nachtrot-Darstellung (Anteil am vollen Rot); bewusst gedämpft.
const RED_GAIN: f32 = 0.85;

/// Schema setzen (wirkt ab dem nächsten Bild).
pub fn apply(theme: UiTheme) {
    NIGHT_RED.store(theme == UiTheme::NightRed, Ordering::Relaxed);
}

/// Plugin einmal beim Start registrieren.
pub fn install(ctx: &egui::Context) {
    ctx.add_plugin(NightRedFilter);
    // egui setzt kleine Schrift auf 9 pt (Fließtext 12.5 pt); nachts am Laptop ist das kaum lesbar
    ctx.all_styles_mut(|style| {
        style
            .text_styles
            .insert(egui::TextStyle::Small, egui::FontId::proportional(SMALL_TEXT_PT));
    });
}

/// Größe der kleinen Schrift (Hinweise, Einheiten, Nebenzeilen).
const SMALL_TEXT_PT: f32 = 11.0;

/// Bildet eine Farbe auf Rot gleicher Helligkeit ab. Color32 ist vormultipliziert; die
/// Helligkeit ist linear in den Kanälen, Alpha bleibt.
pub fn to_night_red(c: Color32) -> Color32 {
    if c == Color32::PLACEHOLDER {
        // Platzhalter ersetzt egui erst beim Zeichnen durch die Textfarbe
        return c;
    }
    let lum = 0.299 * c.r() as f32 + 0.587 * c.g() as f32 + 0.114 * c.b() as f32;
    let r = (lum * RED_GAIN).round().clamp(0.0, c.a() as f32) as u8;
    Color32::from_rgba_premultiplied(r, 0, 0, c.a())
}

fn map_stroke(s: &mut Stroke) {
    s.color = to_night_red(s.color);
}

fn map_path_stroke(s: &mut PathStroke) {
    if let ColorMode::Solid(c) = &mut s.color {
        *c = to_night_red(*c);
    }
}

fn map_mesh(m: &mut Mesh) {
    for v in &mut m.vertices {
        v.color = to_night_red(v.color);
    }
}

fn map_shape(shape: &mut Shape) {
    match shape {
        Shape::Noop | Shape::Callback(_) | Shape::Clear(_) => {}
        Shape::Vec(shapes) => shapes.iter_mut().for_each(map_shape),
        Shape::Circle(c) => {
            c.fill = to_night_red(c.fill);
            map_stroke(&mut c.stroke);
        }
        Shape::Ellipse(e) => {
            e.fill = to_night_red(e.fill);
            map_stroke(&mut e.stroke);
        }
        Shape::LineSegment { stroke, .. } => map_stroke(stroke),
        Shape::Path(p) => {
            p.fill = to_night_red(p.fill);
            map_path_stroke(&mut p.stroke);
        }
        Shape::Band(b) => {
            b.fill = to_night_red(b.fill);
            map_stroke(&mut b.stroke);
        }
        Shape::Rect(r) => {
            // Bei Bildern (Brush) multipliziert fill die Textur: Weiß wird Rot, das Bild zeigt
            // dann seinen Rotkanal
            r.fill = to_night_red(r.fill);
            map_stroke(&mut r.stroke);
        }
        Shape::Text(t) => {
            t.fallback_color = to_night_red(t.fallback_color);
            t.override_text_color = t.override_text_color.map(to_night_red);
            map_stroke(&mut t.underline);
            let galley = Arc::make_mut(&mut t.galley);
            for placed in &mut galley.rows {
                map_mesh(&mut Arc::make_mut(&mut placed.row).visuals.mesh);
            }
        }
        Shape::Mesh(m) => map_mesh(Arc::make_mut(m)),
        Shape::QuadraticBezier(q) => {
            q.fill = to_night_red(q.fill);
            map_path_stroke(&mut q.stroke);
        }
        Shape::CubicBezier(c) => {
            c.fill = to_night_red(c.fill);
            map_path_stroke(&mut c.stroke);
        }
    }
}

struct NightRedFilter;

impl egui::Plugin for NightRedFilter {
    fn debug_name(&self) -> &'static str {
        "argus_night_red"
    }

    fn output_hook(&mut self, _ctx: &egui::Context, output: &mut FullOutput) {
        if !NIGHT_RED.load(Ordering::Relaxed) {
            return;
        }
        for ClippedShape { shape, .. } in &mut output.shapes {
            map_shape(shape);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_red_keeps_alpha_and_brightness_order() {
        let white = to_night_red(Color32::WHITE);
        assert_eq!((white.g(), white.b(), white.a()), (0, 0, 255));
        assert!(white.r() > 200);
        let accent = to_night_red(Color32::from_rgb(108, 182, 230));
        let bg = to_night_red(Color32::from_rgb(10, 12, 16));
        assert!(accent.r() > bg.r() && bg.r() < 15);
        let half = to_night_red(Color32::from_white_alpha(128));
        assert_eq!(half.a(), 128);
        assert!(half.r() <= 128);
        assert_eq!(to_night_red(Color32::PLACEHOLDER), Color32::PLACEHOLDER);
    }
}
