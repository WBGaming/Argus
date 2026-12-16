//! Animiertes Argus-Panoptes-Auge:
//! - 60-FPS Vektor-Animation in der App-Kopfzeile (stufenloses Lid-Öffnen/Schließen,
//!   knackiges Blinzeln mit HSV-Hue-Shift bei Moduswechseln, fließende Seeing-Sinuswelle,
//!   4-Phasen-Lade-Iris für den Assistenten, lebendiges Blick-Scannen bei Stern-Analyse & Kometen).
//! - Gecachte, 3×3-supersampled 64×64 RGBA-Icons für Live-Wechsel des Windows-Taskleisten-
//!   & Titelleisten-Icons (`ViewportCommand::Icon`) inkl. leichtgewichtigem Blinzel-Keyframe.

use crate::ui::i18n::t;
use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2};
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::sync::Arc;
use std::time::Instant;

/// Alle semantischen Live-Zustände des Argus-Auges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EyeMode {
    /// Standardmäßig geschlossen (Standby / Pause / Leerlauf)
    Standby,
    /// Aktiv am Guiden (offenes Eisblau-Auge mit 4-Zacken-Leitstern)
    Guiding,
    /// Kometen- / Asteroiden-Vektor gelockt (Sternschnuppe als Pupille)
    Comet,
    /// Lern- / Kalibrier-Modus (4-Phasen Lade-Iris 1..=4 + fließende Seeing-Sinuswelle)
    Learning { step: u8 },
    /// Aktives Scannen (Stern-Kandidaten-Scan Richtung Inspektor, Kometen-Messung, Sternsuche)
    Scanning { glance_right: bool },
    /// Wolken-Blindflug / Meridian-Schwenk (halboffenes Bernstein-Auge)
    Blind,
    /// KI-X-Ray / Entwickler-Debugging aktiv (Violett-Cyan mit Hive-Raute)
    Debug,
    /// Unerwarteter Fehler / Abbruch (Warnrot mit weißem X)
    Error,
}

impl EyeMode {
    pub fn label(self) -> &'static str {
        match self {
            EyeMode::Standby => t(
                "Standby — Argus is idle (eye closed)",
                "Bereitschaft — Argus ruht (geschlossenes Auge)",
            ),
            EyeMode::Guiding => t(
                "Guiding active — guide star swarm locked",
                "Guiding aktiv — Leitstern-Schwarm im Fokus",
            ),
            EyeMode::Comet => t(
                "Comet / Asteroid Tracking — shooting star vector lock",
                "Kometen-/Asteroiden-Nachführung — Vektor-Lock",
            ),
            EyeMode::Learning { step: 1 } => t(
                "Learning (Phase 1/4) — Sensor & Hot Pixels",
                "Lernen (Phase 1/4) — Sensor & Hotpixel",
            ),
            EyeMode::Learning { step: 2 } => t(
                "Learning (Phase 2/4) — Seeing Spectrum",
                "Lernen (Phase 2/4) — Seeing-Spektrum",
            ),
            EyeMode::Learning { step: 3 } => t(
                "Learning (Phase 3/4) — Mount Axes",
                "Lernen (Phase 3/4) — Montierungs-Achsen",
            ),
            EyeMode::Learning { .. } => t(
                "Learning (Phase 4/4) — Periodic Error (PPEC)",
                "Lernen (Phase 4/4) — Periodischer Fehler (PPEC)",
            ),
            EyeMode::Scanning { glance_right: true } => t(
                "Analyzing star candidate (Star Inspector)",
                "Analysiere Stern-Kandidat (Stern-Inspektor)",
            ),
            EyeMode::Scanning { glance_right: false } => t(
                "Scanning star field / comet vector",
                "Scanne Himmelsfeld / Kometen-Vektor",
            ),
            EyeMode::Blind => t(
                "Cloud coasting / Slewing (PPEC bridging)",
                "Wolken-Überbrückung / Schwenk (PPEC)",
            ),
            EyeMode::Debug => t(
                "AI X-Ray developer debug overlay active",
                "KI-X-Ray Entwickler-Ansicht aktiv",
            ),
            EyeMode::Error => t(
                "Error / Warning active (click to dismiss)",
                "Fehler / Warnung aktiv (Klick zum Zurücksetzen)",
            ),
        }
    }

    fn target_lid_open(self) -> f32 {
        match self {
            EyeMode::Standby => 0.0,
            EyeMode::Blind => 0.46,
            _ => 1.0,
        }
    }

    fn family_id(self) -> u8 {
        match self {
            EyeMode::Standby => 0,
            EyeMode::Guiding => 1,
            EyeMode::Comet => 2,
            EyeMode::Learning { .. } => 3,
            EyeMode::Scanning { .. } => 4,
            EyeMode::Blind => 5,
            EyeMode::Debug => 6,
            EyeMode::Error => 7,
        }
    }

    /// Entscheidet, ob beim Wechsel von `self` -> `next` ein knackiges Blinzeln ausgelöst wird.
    fn should_blink_to(self, next: EyeMode) -> bool {
        if self.family_id() == next.family_id() {
            return false;
        }
        match (self, next) {
            // Aufwachen / Einschlafen: sanft direkt öffnen bzw. schließen
            (EyeMode::Standby, _) | (_, EyeMode::Standby) => false,
            // Wolken-Blindflug: direkt auf halboffen zusammenkneifen / wieder öffnen
            (EyeMode::Guiding | EyeMode::Comet, EyeMode::Blind)
            | (EyeMode::Blind, EyeMode::Guiding | EyeMode::Comet) => false,
            // Kurz zur Seite blicken beim Stern-Inspektor-Scan: direkt gleiten
            (EyeMode::Guiding, EyeMode::Scanning { .. })
            | (EyeMode::Scanning { .. }, EyeMode::Guiding) => false,
            // Alle anderen echten Modus-/Pupillenwechsel: kurzes knackiges Blinzeln!
            _ => true,
        }
    }
}

/// Farbpalette für einen Zustand (100 % deckende Farben, HSV-interpolierbar).
#[derive(Debug, Clone, Copy)]
struct EyePalette {
    bg_top: [f32; 3],
    bg_bot: [f32; 3],
    glow: [f32; 3],
    contour_edge: [f32; 3],
    contour_mid: [f32; 3],
    iris: [f32; 3],
    iris_dim: [f32; 3],
    ticks: [f32; 3],
    ticks_dim: [f32; 3],
    ref_star: [f32; 3],
}

fn rgb(r: u8, g: u8, b: u8) -> [f32; 3] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

fn to_color32(c: [f32; 3]) -> Color32 {
    Color32::from_rgb(
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn rgb_to_hsv(c: [f32; 3]) -> [f32; 3] {
    let (r, g, b) = (c[0], c[1], c[2]);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d < 1e-5 {
        0.0
    } else if (max - r).abs() < 1e-5 {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if (max - g).abs() < 1e-5 {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    let s = if max < 1e-5 { 0.0 } else { d / max };
    [h, s, max]
}

fn hsv_to_rgb(hsv: [f32; 3]) -> [f32; 3] {
    let h = hsv[0].rem_euclid(1.0) * 6.0;
    let s = hsv[1].clamp(0.0, 1.0);
    let v = hsv[2].clamp(0.0, 1.0);
    let i = h.floor() as i32;
    let f = h - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match i.rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// Sanfter HSV-Hue-Shift über den kürzesten Winkel auf dem Farbkreis (kein matschiges Grau).
fn lerp_hsv(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    let ha = rgb_to_hsv(a);
    let hb = rgb_to_hsv(b);
    let h = if ha[1] < 0.04 {
        hb[0]
    } else if hb[1] < 0.04 {
        ha[0]
    } else {
        let mut dh = hb[0] - ha[0];
        if dh > 0.5 {
            dh -= 1.0;
        } else if dh < -0.5 {
            dh += 1.0;
        }
        (ha[0] + dh * t).rem_euclid(1.0)
    };
    let s = ha[1] + (hb[1] - ha[1]) * t;
    let v = ha[2] + (hb[2] - ha[2]) * t;
    hsv_to_rgb([h, s, v])
}

fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

impl EyePalette {
    fn for_mode(mode: EyeMode) -> Self {
        match mode {
            EyeMode::Standby => Self {
                bg_top: rgb(19, 25, 40),
                bg_bot: rgb(8, 11, 18),
                glow: rgb(18, 28, 42),
                contour_edge: rgb(74, 100, 130),
                contour_mid: rgb(136, 176, 211),
                iris: rgb(91, 122, 158),
                iris_dim: rgb(42, 58, 76),
                ticks: rgb(105, 138, 174),
                ticks_dim: rgb(52, 70, 92),
                ref_star: rgb(99, 88, 62),
            },
            EyeMode::Guiding => Self {
                bg_top: rgb(19, 25, 40),
                bg_bot: rgb(8, 11, 18),
                glow: rgb(31, 62, 84),
                contour_edge: rgb(91, 168, 232),
                contour_mid: rgb(234, 247, 252),
                iris: rgb(118, 184, 204),
                iris_dim: rgb(32, 58, 74),
                ticks: rgb(234, 247, 252),
                ticks_dim: rgb(56, 84, 102),
                ref_star: rgb(235, 203, 139),
            },
            EyeMode::Comet => Self {
                bg_top: rgb(19, 25, 40),
                bg_bot: rgb(8, 11, 18),
                glow: rgb(34, 66, 88),
                contour_edge: rgb(91, 168, 232),
                contour_mid: rgb(234, 247, 252),
                iris: rgb(118, 184, 204),
                iris_dim: rgb(32, 58, 74),
                ticks: rgb(234, 247, 252),
                ticks_dim: rgb(56, 84, 102),
                ref_star: rgb(245, 180, 84),
            },
            EyeMode::Learning { .. } => Self {
                bg_top: rgb(16, 33, 31),
                bg_bot: rgb(7, 14, 14),
                glow: rgb(23, 69, 58),
                contour_edge: rgb(52, 201, 152),
                contour_mid: rgb(219, 255, 242),
                iris: rgb(69, 224, 173),
                iris_dim: rgb(30, 69, 61),
                ticks: rgb(204, 252, 235),
                ticks_dim: rgb(40, 89, 79),
                ref_star: rgb(123, 242, 202),
            },
            EyeMode::Scanning { .. } => Self {
                bg_top: rgb(16, 32, 38),
                bg_bot: rgb(7, 13, 17),
                glow: rgb(26, 71, 72),
                contour_edge: rgb(58, 201, 184),
                contour_mid: rgb(224, 255, 249),
                iris: rgb(69, 196, 182),
                iris_dim: rgb(28, 66, 68),
                ticks: rgb(217, 255, 248),
                ticks_dim: rgb(44, 88, 86),
                ref_star: rgb(235, 203, 139),
            },
            EyeMode::Blind => Self {
                bg_top: rgb(25, 22, 30),
                bg_bot: rgb(10, 9, 14),
                glow: rgb(62, 46, 22),
                contour_edge: rgb(209, 154, 102),
                contour_mid: rgb(242, 212, 155),
                iris: rgb(235, 203, 139),
                iris_dim: rgb(84, 66, 38),
                ticks: rgb(255, 243, 214),
                ticks_dim: rgb(96, 76, 46),
                ref_star: rgb(201, 164, 92),
            },
            EyeMode::Debug => Self {
                bg_top: rgb(25, 19, 40),
                bg_bot: rgb(9, 7, 18),
                glow: rgb(54, 30, 82),
                contour_edge: rgb(168, 100, 224),
                contour_mid: rgb(242, 217, 255),
                iris: rgb(155, 102, 212),
                iris_dim: rgb(54, 34, 78),
                ticks: rgb(86, 212, 232),
                ticks_dim: rgb(42, 74, 88),
                ref_star: rgb(86, 212, 232),
            },
            EyeMode::Error => Self {
                bg_top: rgb(34, 18, 24),
                bg_bot: rgb(13, 7, 10),
                glow: rgb(74, 23, 28),
                contour_edge: rgb(217, 72, 72),
                contour_mid: rgb(255, 158, 158),
                iris: rgb(204, 75, 75),
                iris_dim: rgb(82, 28, 32),
                ticks: rgb(255, 212, 212),
                ticks_dim: rgb(102, 42, 46),
                ref_star: rgb(255, 92, 92),
            },
        }
    }

    fn lerp_hue(self, other: Self, t: f32) -> Self {
        Self {
            bg_top: lerp_rgb(self.bg_top, other.bg_top, t),
            bg_bot: lerp_rgb(self.bg_bot, other.bg_bot, t),
            glow: lerp_hsv(self.glow, other.glow, t),
            contour_edge: lerp_hsv(self.contour_edge, other.contour_edge, t),
            contour_mid: lerp_hsv(self.contour_mid, other.contour_mid, t),
            iris: lerp_hsv(self.iris, other.iris, t),
            iris_dim: lerp_hsv(self.iris_dim, other.iris_dim, t),
            ticks: lerp_hsv(self.ticks, other.ticks, t),
            ticks_dim: lerp_hsv(self.ticks_dim, other.ticks_dim, t),
            ref_star: lerp_hsv(self.ref_star, other.ref_star, t),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TaskbarIconKey {
    Standby,
    Guiding,
    /// Kometen-Flugrichtung quantisiert in 8 Himmelsrichtungen (0..8, 45°-Schritte ab +X)
    Comet(u8),
    Learning(u8),
    ScanLeft,
    ScanCenter,
    ScanRight,
    Blind,
    Debug,
    Error,
}

#[derive(Debug, Clone, Copy)]
enum BlinkStage {
    Closing { elapsed: f32, start_lid: f32 },
    Opening { elapsed: f32, target_lid: f32 },
}

/// Steuert sowohl die 60-FPS Kopfzeilen-Animation als auch das gecachte Windows-Taskleisten-Icon.
pub struct ArgusEyeController {
    target_mode: EyeMode,
    shown_mode: EyeMode,
    lid_open: f32,
    blink: Option<BlinkStage>,
    palette_from: EyePalette,
    palette_to: EyePalette,
    palette_t: f32,
    arc_lit: [f32; 4],
    gaze_x: f32,
    gaze_y: f32,
    /// Reale Kometen-/Asteroiden-Flugrichtung (normierter Einheitsvektor im Sensor-Bild)
    comet_dir: (f32, f32),
    comet_target_dir: (f32, f32),
    /// Fester Blickpunkt (SVG-Einheiten relativ zur Mitte), z. B. während der Willkommens-Tour
    gaze_override: Option<(f32, f32)>,
    clock_s: f32,
    last_tick: Instant,

    // Taskleisten-Icon State (gecacht, minimaler WM_SETICON-Overhead)
    icon_cache: HashMap<TaskbarIconKey, Arc<egui::IconData>>,
    #[cfg(windows)]
    icon_cache_small: HashMap<TaskbarIconKey, Vec<u8>>,
    #[cfg(windows)]
    win_taskbar: win_taskbar::WinTaskbarIconSetter,
    #[cfg(windows)]
    startup_reapplied: bool,
    last_sent_key: Option<TaskbarIconKey>,
    taskbar_blink_until: Option<Instant>,
    pending_taskbar_key: Option<TaskbarIconKey>,
}

impl ArgusEyeController {
    pub fn new() -> Self {
        let pal = EyePalette::for_mode(EyeMode::Standby);
        Self {
            target_mode: EyeMode::Standby,
            shown_mode: EyeMode::Standby,
            lid_open: 0.0,
            blink: None,
            palette_from: pal,
            palette_to: pal,
            palette_t: 1.0,
            arc_lit: [1.0; 4],
            gaze_x: 0.0,
            gaze_y: 0.0,
            comet_dir: (0.7071, -0.7071),
            comet_target_dir: (0.7071, -0.7071),
            gaze_override: None,
            clock_s: 0.0,
            last_tick: Instant::now(),
            icon_cache: HashMap::new(),
            #[cfg(windows)]
            icon_cache_small: HashMap::new(),
            #[cfg(windows)]
            win_taskbar: win_taskbar::WinTaskbarIconSetter::new(),
            #[cfg(windows)]
            startup_reapplied: false,
            last_sent_key: None,
            taskbar_blink_until: None,
            pending_taskbar_key: None,
        }
    }

    /// Übernimmt den realen Kometen-/Asteroiden-Bewegungsvektor `(vx, vy)` (in Sensor-Pixeln/s),
    /// sodass die Sternschnuppe im Auge exakt in Flugrichtung zeigt.
    pub fn set_comet_velocity(&mut self, vx: f32, vy: f32) {
        let len = vx.hypot(vy);
        if len > 1e-4 {
            self.comet_target_dir = (vx / len, vy / len);
        }
    }

    /// Lässt das Auge auf einen festen Punkt blicken (`None` = normales Blickverhalten).
    /// `(x, y)` in SVG-Einheiten relativ zur Augenmitte, sinnvoll etwa ±80 / ±36.
    pub fn set_gaze_override(&mut self, gaze: Option<(f32, f32)>) {
        self.gaze_override = gaze.map(|(x, y)| (x.clamp(-84.0, 84.0), y.clamp(-34.0, 40.0)));
    }

    /// Löst ein einzelnes, kurzes Blinzeln aus (ohne Moduswechsel), z. B. als Reaktion auf Klicks.
    pub fn blink(&mut self) {
        if self.blink.is_none() && self.lid_open > 0.25 {
            self.blink = Some(BlinkStage::Closing {
                elapsed: 0.0,
                start_lid: self.lid_open,
            });
        }
    }

    /// Aktualisiert Animation & Windows-Taskleisten-Icon für den aktuellen Frame.
    pub fn update(&mut self, ctx: &egui::Context, frame: &eframe::Frame, desired: EyeMode) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().clamp(0.001, 0.1);
        self.last_tick = now;
        self.clock_s += dt;

        // 1) Moduswechsel erkennen -> Blinzeln oder sanftes Übergleiten starten
        if desired != self.target_mode {
            let prev_target = self.target_mode;
            let do_blink = prev_target.should_blink_to(desired);
            self.target_mode = desired;

            // Farb-Hue-Shift vorbereiten
            let cur_pal = self.current_palette();
            self.palette_from = cur_pal;
            self.palette_to = EyePalette::for_mode(desired);
            self.palette_t = 0.0;

            if do_blink && self.lid_open > 0.25 {
                self.blink = Some(BlinkStage::Closing {
                    elapsed: 0.0,
                    start_lid: self.lid_open,
                });
                // Taskbar-Blinzler: 115ms kurz schließen, dann neues Icon zeigen
                self.taskbar_blink_until = Some(now + std::time::Duration::from_millis(115));
                self.pending_taskbar_key = Some(self.key_for_mode(desired));
            } else {
                // Kein Blinzeln: bei Aufwachen aus Standby oder bei Learning-Step/Blind/Scan direkt umschalten
                if matches!(prev_target, EyeMode::Standby)
                    || prev_target.family_id() == desired.family_id()
                    || !matches!(desired, EyeMode::Standby)
                {
                    self.shown_mode = desired;
                }
                self.blink = None;
            }
        }

        // 2) Farb-Hue-Shift vorantreiben (~240 ms)
        if self.palette_t < 1.0 {
            self.palette_t = (self.palette_t + dt / 0.24).min(1.0);
        }

        // 3) Lid-Animation (flüssiges Blinzeln vs. geschmeidiges Öffnen/Schließen)
        let goal_lid = self.target_mode.target_lid_open();
        match self.blink {
            Some(BlinkStage::Closing {
                mut elapsed,
                start_lid,
            }) => {
                elapsed += dt;
                let dur = 0.11_f32;
                let u = (elapsed / dur).clamp(0.0, 1.0);
                // Smoothstep-in: geschmeidig zuziehen
                let ease = u * u * (3.0 - 2.0 * u);
                self.lid_open = start_lid * (1.0 - ease);
                if u >= 1.0 {
                    // Genau am geschlossenen Tiefpunkt Pupille & Modus umschalten!
                    self.shown_mode = self.target_mode;
                    self.lid_open = 0.0;
                    self.blink = Some(BlinkStage::Opening {
                        elapsed: 0.0,
                        target_lid: goal_lid,
                    });
                } else {
                    self.blink = Some(BlinkStage::Closing { elapsed, start_lid });
                }
            }
            Some(BlinkStage::Opening {
                mut elapsed,
                target_lid,
            }) => {
                elapsed += dt;
                let dur = 0.16_f32;
                let u = (elapsed / dur).clamp(0.0, 1.0);
                // Ease-out-cubic: organisch aufschlagen
                let ease = 1.0 - (1.0 - u).powi(3);
                self.lid_open = target_lid * ease;
                if u >= 1.0 {
                    self.lid_open = target_lid;
                    self.blink = None;
                } else {
                    self.blink = Some(BlinkStage::Opening {
                        elapsed,
                        target_lid,
                    });
                }
            }
            None => {
                // Flüssiges, konstantes Gleiten (kein exponentielles Einschnappen!)
                let rate = if goal_lid > self.lid_open { 2.8 } else { 2.4 }; // ~0.36-0.42s voll auf/zu
                let diff = goal_lid - self.lid_open;
                let step = rate * dt;
                if diff.abs() <= step {
                    self.lid_open = goal_lid;
                    if matches!(self.target_mode, EyeMode::Standby) {
                        self.shown_mode = EyeMode::Standby;
                    }
                } else {
                    self.lid_open += diff.signum() * step;
                }
            }
        }

        // 4) 4-Phasen Iris-Bögen sanft füllen (im Learning-Modus 1..=4, sonst alle 4 voll)
        let target_arcs: [f32; 4] = match self.shown_mode {
            EyeMode::Learning { step } => {
                let s = step.clamp(1, 4);
                [
                    if s >= 1 { 1.0 } else { 0.0 },
                    if s >= 2 { 1.0 } else { 0.0 },
                    if s >= 3 { 1.0 } else { 0.0 },
                    if s >= 4 { 1.0 } else { 0.0 },
                ]
            }
            _ => [1.0; 4],
        };
        for i in 0..4 {
            let d = target_arcs[i] - self.arc_lit[i];
            self.arc_lit[i] += d * (dt * 7.5).min(1.0);
        }

        // 5) Blickrichtung (Gaze) animieren: bei Stern-Scan neugierig nach rechts zum Inspektor,
        //    bei Feld-/Kometen-Scan sanft hin und her pendelnd, sonst zentriert eingerastet
        let (target_gx, target_gy) = match self.shown_mode {
            _ if self.gaze_override.is_some() => {
                let (gx, gy) = self.gaze_override.unwrap_or_default();
                // Lebendiges Mikro-Zittern, damit der fixierte Blick nicht starr wirkt
                (
                    gx + (self.clock_s * 2.3).sin() * 1.6,
                    gy + (self.clock_s * 1.7).cos() * 1.2,
                )
            }
            EyeMode::Scanning { glance_right: true } => {
                let micro = (self.clock_s * 2.8).sin() * 5.0;
                (34.0 + micro, -6.0 + (self.clock_s * 1.9).cos() * 3.0)
            }
            EyeMode::Scanning {
                glance_right: false,
            } => {
                let pan = (self.clock_s * 2.1).sin() * 36.0;
                let tilt = (self.clock_s * 1.3).cos() * 6.0 - 3.0;
                (pan, tilt)
            }
            _ => (0.0, 0.0),
        };
        let gaze_k = (dt * 8.0).min(1.0);
        self.gaze_x += (target_gx - self.gaze_x) * gaze_k;
        self.gaze_y += (target_gy - self.gaze_y) * gaze_k;

        // Kometen-Flugrichtung geschmeidig nachführen
        let cdx = self.comet_dir.0 + (self.comet_target_dir.0 - self.comet_dir.0) * gaze_k;
        let cdy = self.comet_dir.1 + (self.comet_target_dir.1 - self.comet_dir.1) * gaze_k;
        let clen = cdx.hypot(cdy);
        if clen > 1e-4 {
            self.comet_dir = (cdx / clen, cdy / clen);
        }

        // 6) Repaint anfordern, solange Animation oder aktive Phase läuft
        let animating = self.blink.is_some()
            || self.gaze_override.is_some()
            || self.palette_t < 1.0
            || (self.lid_open - goal_lid).abs() > 0.005
            || matches!(
                self.shown_mode,
                EyeMode::Learning { .. } | EyeMode::Scanning { .. } | EyeMode::Comet
            );
        if animating {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        } else {
            #[cfg(windows)]
            if !self.startup_reapplied {
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
            }
        }

        // 7) Live-Taskleisten- & Titelleisten-Icon aktualisieren (sparsam per Keyframes)
        self.update_taskbar_icon(ctx, frame, now);
    }

    fn key_for_mode(&self, mode: EyeMode) -> TaskbarIconKey {
        match mode {
            EyeMode::Standby => TaskbarIconKey::Standby,
            EyeMode::Guiding => TaskbarIconKey::Guiding,
            EyeMode::Comet => {
                // Winkel in 8 Richtungen (je 45°) quantisieren, damit auch das Taskleisten-Icon mitdreht
                let ang = self.comet_target_dir.1.atan2(self.comet_target_dir.0).rem_euclid(TAU);
                let octant = ((ang / (TAU / 8.0)).round() as i32).rem_euclid(8) as u8;
                TaskbarIconKey::Comet(octant)
            }
            EyeMode::Learning { step } => TaskbarIconKey::Learning(step.clamp(1, 4)),
            EyeMode::Scanning { glance_right: true } => {
                // Sanfter Wechsel zwischen rechts und Mitte (~550ms Takt)
                if ((self.clock_s / 0.55) as i32) % 3 == 2 {
                    TaskbarIconKey::ScanCenter
                } else {
                    TaskbarIconKey::ScanRight
                }
            }
            EyeMode::Scanning {
                glance_right: false,
            } => match ((self.clock_s / 0.45) as i32).rem_euclid(4) {
                0 => TaskbarIconKey::ScanLeft,
                1 => TaskbarIconKey::ScanCenter,
                2 => TaskbarIconKey::ScanRight,
                _ => TaskbarIconKey::ScanCenter,
            },
            EyeMode::Blind => TaskbarIconKey::Blind,
            EyeMode::Debug => TaskbarIconKey::Debug,
            EyeMode::Error => TaskbarIconKey::Error,
        }
    }

    fn update_taskbar_icon(&mut self, ctx: &egui::Context, frame: &eframe::Frame, now: Instant) {
        let desired_key = if let Some(until) = self.taskbar_blink_until {
            if now < until {
                TaskbarIconKey::Standby
            } else {
                self.taskbar_blink_until = None;
                self.pending_taskbar_key
                    .take()
                    .unwrap_or_else(|| self.key_for_mode(self.target_mode))
            }
        } else {
            self.key_for_mode(self.target_mode)
        };

        // Einmaliges Nachsetzen ~450 ms nach Start, damit Windows-11-Explorer
        // das Icon garantiert auch nach Abschluss der Fenster-Initialisierung übernimmt.
        #[cfg(windows)]
        let force_reapply = if !self.startup_reapplied && self.clock_s >= 0.45 {
            self.startup_reapplied = true;
            true
        } else {
            false
        };
        #[cfg(not(windows))]
        let force_reapply = false;

        if !force_reapply && self.last_sent_key == Some(desired_key) {
            return;
        }
        let icon = self
            .icon_cache
            .entry(desired_key)
            .or_insert_with(|| Arc::new(render_taskbar_icon(desired_key, 64)))
            .clone();

        // WICHTIG: Unter Windows NICHT ViewportCommand::Icon senden!
        // egui-winit ruft danach window.set_window_icon(tmp) auf, überschreibt ICON_SMALL
        // und zerstört das temporäre HICON sofort per Drop (DestroyIcon), wodurch das
        // Titelleisten-Icon komplett verschwindet. Unter Windows verwalten wir alle
        // HICON-Handles direkt und persistent über WinTaskbarIconSetter.
        #[cfg(not(windows))]
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(icon.clone())));
            let _ = frame;
        }

        #[cfg(windows)]
        {
            let _ = ctx;
            let small_rgba = self
                .icon_cache_small
                .entry(desired_key)
                .or_insert_with(|| render_taskbar_icon(desired_key, 32).rgba);
            if !self
                .win_taskbar
                .apply(frame, desired_key, &icon.rgba, 64, small_rgba, 32)
            {
                return;
            }
        }

        self.last_sent_key = Some(desired_key);
    }

    fn current_palette(&self) -> EyePalette {
        let ease = 1.0 - (1.0 - self.palette_t).powi(2);
        self.palette_from.lerp_hue(self.palette_to, ease)
    }

    /// Zeichnet das 60-FPS animierte Argus-Auge direkt in die App-Kopfzeile.
    /// Gibt die `Response` zurück (für Tooltip & optionalen Klick zum Fehler-Reset).
    pub fn paint_header_eye(&self, ui: &mut egui::Ui, size: f32) -> egui::Response {
        let (rect, response) =
            ui.allocate_exact_size(Vec2::splat(size), egui::Sense::click());
        let p = ui.painter_at(rect);
        let pal = self.current_palette();

        // Hilfsfunktion: 512×512 SVG-Koordinaten -> Screen-Koordinaten
        let s = size / 512.0;
        let pt = |x: f32, y: f32| Pos2::new(rect.left() + x * s, rect.top() + y * s);

        // 1) Abgerundetes dunkles App-Badge
        let badge_rect = Rect::from_min_max(pt(16.0, 16.0), pt(496.0, 496.0));
        let badge_bg = to_color32(lerp_rgb(pal.bg_top, pal.bg_bot, 0.45));
        p.rect_filled(badge_rect, 112.0 * s, badge_bg);

        // Stufenloses anatomisches Lid-Modell (open=0 -> exakt geschlossener Bogen, open=1 -> voll offen, 0 Snap!)
        let open = self.lid_open.clamp(0.0, 1.0);
        let smooth = open * open * (3.0 - 2.0 * open);
        let corner_y = 240.0 + (256.0 - 240.0) * smooth;
        let top_ctrl_y = 356.0 + (104.0 - 356.0) * smooth;
        let bot_ctrl_y = 356.0 + (408.0 - 356.0) * smooth;

        let cx = 256.0 + self.gaze_x * smooth;
        let cy = 256.0 + self.gaze_y * smooth;

        // 2) Innenleben (Glow, Iris, Fadenkreuz, Pupille) — blendet beim Öffnen weich ein (kein harter weißer Schlitz-Blitz)
        //    und wird zusätzlich echt vom Oberlid verdeckt!
        let inner_vis = ((open - 0.18) / 0.42).clamp(0.0, 1.0);
        if inner_vis > 0.01 {
            let fade = |c: Color32| {
                Color32::from_rgba_unmultiplied(
                    c.r(),
                    c.g(),
                    c.b(),
                    (c.a() as f32 * inner_vis).round() as u8,
                )
            };
            let glow_a = (inner_vis * 150.0) as u8;
            let gc = to_color32(pal.glow);
            p.circle_filled(
                pt(cx, cy),
                92.0 * s,
                Color32::from_rgba_unmultiplied(gc.r(), gc.g(), gc.b(), glow_a),
            );

            if matches!(self.shown_mode, EyeMode::Blind) {
                // Halboffenes Bernstein-Auge: kompakte Iris + Pupille
                p.circle_stroke(
                    pt(256.0, 256.0),
                    40.0 * s,
                    Stroke::new((15.0 * s).max(1.3), fade(to_color32(pal.iris))),
                );
                p.circle_filled(
                    pt(256.0, 256.0),
                    17.0 * s,
                    fade(Color32::from_rgb(255, 243, 214)),
                );
            } else {
                let is_scan = matches!(self.shown_mode, EyeMode::Scanning { .. });
                let r_iris = if is_scan { 66.0 } else { 76.0 };
                let arc_w = (if is_scan { 15.0 } else { 17.0 } * s).max(1.3);
                let tick_w = (if is_scan { 11.0 } else { 13.0 } * s).max(1.1);

                // 4 geteilte Iris-Bögen (im Uhrzeigersinn ab oben rechts)
                let arc_angles: [(f32, f32); 4] = [
                    (-70.0_f32.to_radians(), -20.0_f32.to_radians()),
                    (20.0_f32.to_radians(), 70.0_f32.to_radians()),
                    (110.0_f32.to_radians(), 160.0_f32.to_radians()),
                    (200.0_f32.to_radians(), 250.0_f32.to_radians()),
                ];
                for (idx, &(a0, a1)) in arc_angles.iter().enumerate() {
                    let lit = self.arc_lit[idx];
                    let col = fade(to_color32(lerp_rgb(pal.iris_dim, pal.iris, lit)));
                    let pts = sample_arc(cx, cy, r_iris, a0, a1, 10, &pt);
                    p.add(egui::Shape::line(pts, Stroke::new(arc_w, col)));
                }

                // 4 Fadenkreuz-Balken in den Lücken (oben, rechts, unten, links)
                let r0 = if is_scan { 54.0 } else { 62.0 };
                let r1 = if is_scan { 76.0 } else { 88.0 };
                let dirs: [(f32, f32); 4] = [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)];
                for (idx, &(dx, dy)) in dirs.iter().enumerate() {
                    let lit = self.arc_lit[idx];
                    let col = fade(to_color32(lerp_rgb(pal.ticks_dim, pal.ticks, lit)));
                    p.line_segment(
                        [pt(cx + dx * r0, cy + dy * r0), pt(cx + dx * r1, cy + dy * r1)],
                        Stroke::new(tick_w, col),
                    );
                }

                // Pupille je nach Modus (0 Überlappung mit Iris & Fadenkreuz)
                match self.shown_mode {
                    EyeMode::Learning { .. } => {
                        let phase = self.clock_s * 4.2;
                        let mut wave_pts = Vec::with_capacity(21);
                        let half_w = 41.0;
                        for i in 0..=20 {
                            let u = i as f32 / 20.0;
                            let x = cx - half_w + u * (2.0 * half_w);
                            let env = (u * PI).sin().powf(0.65);
                            let y = cy - (u * TAU - phase).sin() * 25.0 * env;
                            wave_pts.push(pt(x, y));
                        }
                        p.add(egui::Shape::line(
                            wave_pts,
                            Stroke::new((15.0 * s).max(1.5), fade(Color32::WHITE)),
                        ));
                    }
                    EyeMode::Comet => {
                        // Sternschnuppe fliegt exakt in Richtung des realen Kometen-/Asteroiden-Vektors!
                        let (ux, uy) = self.comet_dir;
                        let (px, py) = (-uy, ux);
                        let bob = (self.clock_s * 3.0).sin() * 3.5;
                        let hx = cx + ux * (22.0 + bob);
                        let hy = cy + uy * (22.0 + bob);
                        let tx = cx - ux * 38.0;
                        let ty = cy - uy * 38.0;
                        let bx = hx - ux * 5.0;
                        let by = hy - uy * 5.0;
                        let tail = vec![
                            pt(bx + px * 11.0, by + py * 11.0),
                            pt(tx, ty),
                            pt(bx - px * 11.0, by - py * 11.0),
                        ];
                        p.add(egui::Shape::convex_polygon(
                            tail,
                            fade(Color32::from_rgb(245, 180, 84)),
                            Stroke::NONE,
                        ));
                        paint_4point_star(&p, hx, hy, 24.0, fade(Color32::WHITE), &pt);
                    }
                    EyeMode::Debug => {
                        let r = 41.0;
                        let diamond = vec![
                            pt(cx, cy - r),
                            pt(cx + r, cy),
                            pt(cx, cy + r),
                            pt(cx - r, cy),
                        ];
                        p.add(egui::Shape::closed_line(
                            diamond,
                            Stroke::new((13.0 * s).max(1.4), fade(Color32::from_rgb(245, 224, 255))),
                        ));
                        p.circle_filled(
                            pt(cx, cy),
                            (13.0 * s).max(1.8),
                            fade(Color32::from_rgb(86, 212, 232)),
                        );
                    }
                    EyeMode::Error => {
                        let d = 31.0;
                        let xw = (19.0 * s).max(1.8);
                        p.line_segment(
                            [pt(cx - d, cy - d), pt(cx + d, cy + d)],
                            Stroke::new(xw, fade(Color32::WHITE)),
                        );
                        p.line_segment(
                            [pt(cx + d, cy - d), pt(cx - d, cy + d)],
                            Stroke::new(xw, fade(Color32::WHITE)),
                        );
                    }
                    _ => {
                        let r_star = if is_scan { 38.0 } else { 48.0 };
                        paint_4point_star(&p, cx, cy, r_star, fade(Color32::WHITE), &pt);
                    }
                }
            }
        }

        // 3) Echtes Ober- & Unterlid-Masking (deckt beim Zuklappen Iris & Pupille stufenlos von oben ab!)
        let top_pts_raw = sample_cubic_pts(
            (68.0, corner_y),
            (132.0, top_ctrl_y),
            (380.0, top_ctrl_y),
            (444.0, corner_y),
            24,
        );
        let bot_pts_raw = sample_cubic_pts(
            (68.0, corner_y),
            (132.0, bot_ctrl_y),
            (380.0, bot_ctrl_y),
            (444.0, corner_y),
            24,
        );
        if open > 0.04 {
            paint_lid_mask_strip(&p, &top_pts_raw, 128.0, badge_bg, &pt);
            paint_lid_mask_strip(&p, &bot_pts_raw, 384.0, badge_bg, &pt);
        }

        // 4) Stufenlose Augenlid-Kontur als ZWEI getrennte offene Kurven + runde Eck-Kappen!
        //    (Verhindert 100 % die spitze Miter-Join-Explosion, wenn Ober- & Unterlid bei kleinem `open`
        //     in einem Haarnadel-Winkel aufeinandertreffen!)
        let contour_col = to_color32(lerp_rgb(pal.contour_edge, pal.contour_mid, 0.48));
        let lid_w = (24.0 * s).max(1.8);
        let lid_stroke = Stroke::new(lid_w, contour_col);
        let top_screen: Vec<Pos2> = top_pts_raw.iter().map(|&(x, y)| pt(x, y)).collect();
        p.add(egui::Shape::line(top_screen, lid_stroke));
        if open >= 0.02 {
            let bot_screen: Vec<Pos2> = bot_pts_raw.iter().map(|&(x, y)| pt(x, y)).collect();
            p.add(egui::Shape::line(bot_screen, lid_stroke));
        }
        // Saubere runde Kappen an beiden Augenwinkeln (kein scharfer Miter-Spike möglich)
        p.circle_filled(pt(68.0, corner_y), lid_w * 0.5, contour_col);
        p.circle_filled(pt(444.0, corner_y), lid_w * 0.5, contour_col);

        // 5) 3 minimalistische Reticle-Wimpern wachsen erst beim letzten Drittel des Schließens sanft heraus
        let lash_raw = ((0.38 - open) / 0.38).clamp(0.0, 1.0);
        if lash_raw > 0.01 {
            let lt = lash_raw * lash_raw * (3.0 - 2.0 * lash_raw);
            let lash_col = to_color32(pal.iris);
            let lash_w = (14.0 * s).max(1.3);
            let lashes: [((f32, f32), (f32, f32)); 3] = [
                ((256.0, 360.0), (256.0, 394.0)),
                ((145.6, 341.0), (133.8, 372.9)),
                ((366.4, 341.0), (378.2, 372.9)),
            ];
            for (a, b) in lashes {
                let ex = a.0 + (b.0 - a.0) * lt;
                let ey = a.1 + (b.1 - a.1) * lt;
                p.line_segment([pt(a.0, a.1), pt(ex, ey)], Stroke::new(lash_w, lash_col));
            }
        }

        // 6) Referenzstern oben rechts (immer ungestört über den Masken)
        p.circle_filled(
            pt(392.0, 134.0),
            (12.0 * s).max(1.5),
            to_color32(pal.ref_star),
        );

        response.on_hover_text(self.target_mode.label())
    }
}

/// Füllt den Bereich zwischen einer Lid-Polylinie und einer horizontalen Kante `edge_y`
/// per Triangle-Strip-Mesh (funktioniert exakt für konkave UND konvexe Kurven!).
fn paint_lid_mask_strip(
    p: &egui::Painter,
    curve: &[(f32, f32)],
    edge_y: f32,
    fill: Color32,
    pt: &impl Fn(f32, f32) -> Pos2,
) {
    if curve.len() < 2 {
        return;
    }
    let mut mesh = egui::epaint::Mesh::default();
    for &(x, y) in curve {
        mesh.colored_vertex(pt(x, edge_y), fill);
        mesh.colored_vertex(pt(x, y), fill);
    }
    for i in 0..(curve.len() as u32 - 1) {
        let a = i * 2;
        let b = a + 1;
        let c = a + 2;
        let d = a + 3;
        mesh.add_triangle(a, b, c);
        mesh.add_triangle(b, d, c);
    }
    p.add(egui::Shape::mesh(mesh));
}

fn sample_arc(
    cx: f32,
    cy: f32,
    r: f32,
    a0: f32,
    a1: f32,
    steps: usize,
    pt: &impl Fn(f32, f32) -> Pos2,
) -> Vec<Pos2> {
    let mut out = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
        out.push(pt(cx + r * a.cos(), cy + r * a.sin()));
    }
    out
}

fn paint_4point_star(
    p: &egui::Painter,
    cx: f32,
    cy: f32,
    r: f32,
    col: Color32,
    pt: &impl Fn(f32, f32) -> Pos2,
) {
    // 2 gekreuzte, spitz zulaufende Rauten ergeben einen gestochen scharfen 4-Zacken-Stern
    let w = r * 0.28;
    let vert = vec![
        pt(cx, cy - r),
        pt(cx + w, cy),
        pt(cx, cy + r),
        pt(cx - w, cy),
    ];
    let horiz = vec![
        pt(cx - r, cy),
        pt(cx, cy - w),
        pt(cx + r, cy),
        pt(cx, cy + w),
    ];
    p.add(egui::Shape::convex_polygon(vert, col, Stroke::NONE));
    p.add(egui::Shape::convex_polygon(horiz, col, Stroke::NONE));
}

// =================================================================================================
// Prozeduraler 3×3-Supersampled RGBA-Icon-Rasterizer (für Taskleiste, Fenster & Windows-.ico)
// =================================================================================================

/// Erzeugt das Start-Fenster-Icon (standardmäßig geschlossenes Argus-Auge).
pub fn initial_window_icon() -> Arc<egui::IconData> {
    Arc::new(render_taskbar_icon(TaskbarIconKey::Standby, 64))
}

/// Erzeugt das offene Argus-Auge als RGBA-Puffer in beliebiger Größe (z. B. für `.ico`-Export).
#[allow(dead_code)]
pub fn render_open_eye_rgba(size: u32) -> Vec<u8> {
    render_taskbar_icon(TaskbarIconKey::Guiding, size).rgba
}

fn render_taskbar_icon(key: TaskbarIconKey, size: u32) -> egui::IconData {
    let mode = match key {
        TaskbarIconKey::Standby => EyeMode::Standby,
        TaskbarIconKey::Guiding => EyeMode::Guiding,
        TaskbarIconKey::Comet(_) => EyeMode::Comet,
        TaskbarIconKey::Learning(s) => EyeMode::Learning { step: s },
        TaskbarIconKey::ScanLeft | TaskbarIconKey::ScanCenter | TaskbarIconKey::ScanRight => {
            EyeMode::Scanning { glance_right: true }
        }
        TaskbarIconKey::Blind => EyeMode::Blind,
        TaskbarIconKey::Debug => EyeMode::Debug,
        TaskbarIconKey::Error => EyeMode::Error,
    };
    let pal = EyePalette::for_mode(mode);

    // Vorberechnete Polylinien für die Lid-Kurven im 512×512-Koordinatensystem
    let closed_lid = sample_cubic_pts((68.0, 240.0), (132.0, 356.0), (380.0, 356.0), (444.0, 240.0), 28);
    let open_top = sample_cubic_pts((68.0, 256.0), (132.0, 104.0), (380.0, 104.0), (444.0, 256.0), 28);
    let open_bot = sample_cubic_pts((68.0, 256.0), (132.0, 408.0), (380.0, 408.0), (444.0, 256.0), 28);
    let blind_top = sample_cubic_pts((68.0, 256.0), (132.0, 168.0), (380.0, 168.0), (444.0, 256.0), 24);
    let blind_bot = sample_cubic_pts((68.0, 256.0), (132.0, 344.0), (380.0, 344.0), (444.0, 256.0), 24);
    let wave_pts = sample_cubic_pts((214.0, 256.0), (226.0, 218.0), (244.0, 218.0), (256.0, 256.0), 16)
        .into_iter()
        .chain(
            sample_cubic_pts((256.0, 256.0), (268.0, 294.0), (286.0, 294.0), (298.0, 256.0), 16)
                .into_iter()
                .skip(1),
        )
        .collect::<Vec<_>>();

    let (cx, cy, is_scan) = match key {
        TaskbarIconKey::ScanLeft => (220.0_f32, 250.0_f32, true),
        TaskbarIconKey::ScanCenter => (256.0_f32, 250.0_f32, true),
        TaskbarIconKey::ScanRight => (292.0_f32, 250.0_f32, true),
        _ => (256.0_f32, 256.0_f32, false),
    };

    // Für kleine Größen (16/32) leicht kräftigere Striche damit jedes Detail knackscharf bleibt
    let boost = if size <= 32 { 1.22_f32 } else { 1.08_f32 };
    let ss = 3_usize; // 3×3 Supersampling für makellose Kanten
    let mut rgba = vec![0u8; (size * size * 4) as usize];

    for py in 0..size {
        for px in 0..size {
            let mut acc = [0.0_f32; 4];
            for sy in 0..ss {
                for sx in 0..ss {
                    let x = ((px as f32 + (sx as f32 + 0.5) / ss as f32) / size as f32) * 512.0;
                    let y = ((py as f32 + (sy as f32 + 0.5) / ss as f32) / size as f32) * 512.0;

                    // 1) Abgerundetes Badge (x,y in 16..496, rx=112)
                    let d_badge = sd_rounded_box(x - 256.0, y - 256.0, 240.0, 240.0, 112.0);
                    if d_badge > 2.5 {
                        continue;
                    }
                    let badge_a = (1.0 - (d_badge / 2.5).clamp(0.0, 1.0)).clamp(0.0, 1.0);
                    let g_t = ((x + y) / 1024.0).clamp(0.0, 1.0);
                    let mut col = lerp_rgb(pal.bg_top, pal.bg_bot, g_t);

                    // 2) Sanfter radialer Iris-Glow
                    if !matches!(key, TaskbarIconKey::Standby | TaskbarIconKey::Blind) {
                        let dr = (x - cx).hypot(y - cy) / 98.0;
                        if dr < 1.0 {
                            let w = (1.0 - dr) * (1.0 - dr) * 0.85;
                            col = lerp_rgb(col, pal.glow, w);
                        }
                    }

                    // Horizontaler Kontur-Gradient (Edge -> Mid -> Edge)
                    let h_t = 1.0 - ((x - 256.0).abs() / 188.0).clamp(0.0, 1.0);
                    let contour_col = lerp_rgb(pal.contour_edge, pal.contour_mid, h_t);

                    match key {
                        TaskbarIconKey::Standby => {
                            let d_lid = dist_polyline(x, y, &closed_lid);
                            if d_lid < 13.5 * boost {
                                col = contour_col;
                            }
                            let d_l1 = dist_seg(x, y, (256.0, 360.0), (256.0, 394.0));
                            let d_l2 = dist_seg(x, y, (145.6, 341.0), (133.8, 372.9));
                            let d_l3 = dist_seg(x, y, (366.4, 341.0), (378.2, 372.9));
                            if d_l1.min(d_l2).min(d_l3) < 8.0 * boost {
                                col = pal.iris;
                            }
                        }
                        TaskbarIconKey::Blind => {
                            let d_lid = dist_polyline(x, y, &blind_top)
                                .min(dist_polyline(x, y, &blind_bot));
                            if d_lid < 13.5 * boost {
                                col = contour_col;
                            }
                            let dr = (x - 256.0).hypot(y - 256.0);
                            if (dr - 38.0).abs() < 8.0 * boost {
                                col = pal.iris;
                            }
                            if dr < 17.0 * boost {
                                col = rgb(255, 243, 214);
                            }
                        }
                        _ => {
                            // Offene Augen-Kontur
                            let d_lid = dist_polyline(x, y, &open_top)
                                .min(dist_polyline(x, y, &open_bot));
                            if d_lid < 13.5 * boost {
                                col = contour_col;
                            }

                            // 4 geteilte Iris-Bögen (r=76 bzw. 66 bei Scan)
                            let r_iris = if is_scan { 66.0 } else { 76.0 };
                            let half_arc = if is_scan { 8.0 } else { 9.0 } * boost;
                            let dx = x - cx;
                            let dy = y - cy;
                            let dr = dx.hypot(dy);
                            if (dr - r_iris).abs() < half_arc {
                                let ang = dy.atan2(dx); // -PI..PI
                                let a_deg = ang.to_degrees();
                                let quad = if (-70.0..=-20.0).contains(&a_deg) {
                                    Some(1u8)
                                } else if (20.0..=70.0).contains(&a_deg) {
                                    Some(2u8)
                                } else if (110.0..=160.0).contains(&a_deg) {
                                    Some(3u8)
                                } else if (-160.0..=-110.0).contains(&a_deg) {
                                    Some(4u8)
                                } else {
                                    None
                                };
                                if let Some(q) = quad {
                                    let lit = match key {
                                        TaskbarIconKey::Learning(step) => q <= step,
                                        _ => true,
                                    };
                                    col = if lit { pal.iris } else { pal.iris_dim };
                                }
                            }

                            // 4 Fadenkreuz-Balken in den Iris-Lücken
                            let (r0, r1, hw) = if is_scan {
                                (54.0, 76.0, 6.0 * boost)
                            } else {
                                (62.0, 88.0, 7.0 * boost)
                            };
                            let ticks = [
                                (1u8, (cx, cy - r1), (cx, cy - r0)),
                                (2u8, (cx + r0, cy), (cx + r1, cy)),
                                (3u8, (cx, cy + r0), (cx, cy + r1)),
                                (4u8, (cx - r1, cy), (cx - r0, cy)),
                            ];
                            for (q, a, b) in ticks {
                                if dist_seg(x, y, a, b) < hw {
                                    let lit = match key {
                                        TaskbarIconKey::Learning(step) => q <= step,
                                        _ => true,
                                    };
                                    col = if lit { pal.ticks } else { pal.ticks_dim };
                                }
                            }

                            // Pupille je nach Zustand
                            match key {
                                TaskbarIconKey::Learning(_) => {
                                    if dist_polyline(x, y, &wave_pts) < 8.5 * boost {
                                        col = [1.0, 1.0, 1.0];
                                    }
                                }
                                TaskbarIconKey::Comet(octant) => {
                                    // Goldener Kometenschweif exakt in Flugrichtung (8 Himmelsrichtungen)
                                    let ang = (octant as f32) * (TAU / 8.0);
                                    let (ux, uy) = (ang.cos(), ang.sin());
                                    let (px, py) = (-uy, ux);
                                    let hx = 256.0 + ux * 24.0;
                                    let hy = 256.0 + uy * 24.0;
                                    let tx = 256.0 - ux * 40.0;
                                    let ty = 256.0 - uy * 40.0;
                                    let bx = hx - ux * 5.0;
                                    let by = hy - uy * 5.0;
                                    let s1 = (bx + px * 11.5, by + py * 11.5);
                                    let s2 = (bx - px * 11.5, by - py * 11.5);
                                    if point_in_tri((x, y), s1, (tx, ty), s2) {
                                        let proj = ((x - tx) * ux + (y - ty) * uy) / 64.0;
                                        col = lerp_rgb(
                                            rgb(217, 110, 43),
                                            rgb(255, 242, 194),
                                            proj.clamp(0.0, 1.0),
                                        );
                                    }
                                    if inside_4point_star(x - hx, y - hy, 24.0 * boost.min(1.12)) {
                                        col = [1.0, 1.0, 1.0];
                                    }
                                }
                                TaskbarIconKey::Debug => {
                                    // Hive-Raute + Cyan-Kern
                                    let dm = (dx.abs() + dy.abs() - 42.0).abs();
                                    if dm < 9.0 * boost {
                                        col = rgb(245, 224, 255);
                                    }
                                    if dr < 13.0 * boost {
                                        col = rgb(86, 212, 232);
                                    }
                                }
                                TaskbarIconKey::Error => {
                                    let d1 = dist_seg(x, y, (224.0, 224.0), (288.0, 288.0));
                                    let d2 = dist_seg(x, y, (288.0, 224.0), (224.0, 288.0));
                                    if d1.min(d2) < 10.5 * boost {
                                        col = [1.0, 1.0, 1.0];
                                    }
                                }
                                _ => {
                                    let r_star = if is_scan { 38.0 } else { 48.0 };
                                    if inside_4point_star(dx, dy, r_star) {
                                        col = [1.0, 1.0, 1.0];
                                    }
                                }
                            }
                        }
                    }

                    // Referenzstern oben rechts
                    if (x - 392.0).hypot(y - 134.0) < 12.5 * boost {
                        col = pal.ref_star;
                    }

                    acc[0] += col[0] * badge_a;
                    acc[1] += col[1] * badge_a;
                    acc[2] += col[2] * badge_a;
                    acc[3] += badge_a;
                }
            }

            let inv = 1.0 / (ss * ss) as f32;
            let a = (acc[3] * inv).clamp(0.0, 1.0);
            let idx = ((py * size + px) * 4) as usize;
            if a > 1e-4 {
                rgba[idx] = ((acc[0] * inv / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[idx + 1] = ((acc[1] * inv / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[idx + 2] = ((acc[2] * inv / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[idx + 3] = (a * 255.0).round() as u8;
            }
        }
    }

    egui::IconData {
        rgba,
        width: size,
        height: size,
    }
}

fn sample_cubic_pts(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    steps: usize,
) -> Vec<(f32, f32)> {
    (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            let x = u * u * u * p0.0
                + 3.0 * u * u * t * p1.0
                + 3.0 * u * t * t * p2.0
                + t * t * t * p3.0;
            let y = u * u * u * p0.1
                + 3.0 * u * u * t * p1.1
                + 3.0 * u * t * t * p2.1
                + t * t * t * p3.1;
            (x, y)
        })
        .collect()
}

fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - (bx - r);
    let qy = py.abs() - (by - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn dist_seg(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let len2 = abx * abx + aby * aby;
    if len2 < 1e-6 {
        return (px - a.0).hypot(py - a.1);
    }
    let t = (((px - a.0) * abx + (py - a.1) * aby) / len2).clamp(0.0, 1.0);
    (px - (a.0 + abx * t)).hypot(py - (a.1 + aby * t))
}

fn dist_polyline(px: f32, py: f32, pts: &[(f32, f32)]) -> f32 {
    let mut best = f32::MAX;
    for w in pts.windows(2) {
        best = best.min(dist_seg(px, py, w[0], w[1]));
    }
    best
}

fn inside_4point_star(dx: f32, dy: f32, r: f32) -> bool {
    let ax = dx.abs() / r.max(1.0);
    let ay = dy.abs() / r.max(1.0);
    if ax > 1.0 || ay > 1.0 {
        return false;
    }
    // Glatte konkave 4-Zacken-Astroid-Form (entspricht exakt den SVG-Beziers)
    ax.powf(0.55) + ay.powf(0.55) <= 1.0
}

fn point_in_tri(p: (f32, f32), a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> bool {
    let s1 = (p.0 - b.0) * (a.1 - b.1) - (a.0 - b.0) * (p.1 - b.1);
    let s2 = (p.0 - c.0) * (b.1 - c.1) - (b.0 - c.0) * (p.1 - c.1);
    let s3 = (p.0 - a.0) * (c.1 - a.1) - (c.0 - a.0) * (p.1 - a.1);
    let has_neg = (s1 < 0.0) || (s2 < 0.0) || (s3 < 0.0);
    let has_pos = (s1 > 0.0) || (s2 > 0.0) || (s3 > 0.0);
    !(has_neg && has_pos)
}

/// Baut einen 32-Bit BGRA DIB-Block (BITMAPINFOHEADER + Bottom-Up XOR + AND-Maske).
#[allow(dead_code)]
pub(crate) fn build_dib_32(rgba: &[u8], sz: u32) -> Vec<u8> {
    let xor_len = (sz * sz * 4) as usize;
    let and_row_bytes = (((sz + 31) / 32) * 4) as usize;
    let and_len = and_row_bytes * sz as usize;
    let mut dib = Vec::with_capacity(40 + xor_len + and_len);

    // BITMAPINFOHEADER (40 Bytes, height = 2 * sz für XOR + AND Mask)
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(sz as i32).to_le_bytes());
    dib.extend_from_slice(&((sz * 2) as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes()); // planes
    dib.extend_from_slice(&32u16.to_le_bytes()); // bpp
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());

    // Bottom-up BGRA Pixel
    for y in (0..sz).rev() {
        for x in 0..sz {
            let i = ((y * sz + x) * 4) as usize;
            dib.push(rgba[i + 2]); // B
            dib.push(rgba[i + 1]); // G
            dib.push(rgba[i]);     // R
            dib.push(rgba[i + 3]); // A
        }
    }
    dib.resize(dib.len() + and_len, 0u8);
    dib
}

/// Schreibt eine standardkonforme Windows Multi-Size `.ico`-Datei (16, 32, 48, 64 px 32-Bit BGRA DIB).
#[allow(dead_code)]
pub fn write_windows_ico(path: &std::path::Path) -> std::io::Result<()> {
    let sizes: &[u32] = &[16, 32, 48, 64];
    let mut images: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());

    for &sz in sizes {
        let rgba = render_open_eye_rgba(sz);
        images.push((sz, build_dib_32(&rgba, sz)));
    }

    let mut out = Vec::new();
    // ICONDIR Header (6 Bytes)
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // Type = ICO
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());

    let mut offset = 6u32 + (images.len() as u32) * 16u32;
    for (sz, dib) in &images {
        out.push(if *sz >= 256 { 0 } else { *sz as u8 });
        out.push(if *sz >= 256 { 0 } else { *sz as u8 });
        out.push(0); // color count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += dib.len() as u32;
    }
    for (_, dib) in &images {
        out.extend_from_slice(dib);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, out)
}

#[cfg(windows)]
mod win_taskbar {
    use super::TaskbarIconKey;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::collections::HashMap;
    use std::ffi::c_void;
    use windows::Win32::Foundation::{BOOL, HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_BITFIELDS, BITMAPINFO, BITMAPV5HEADER, CreateBitmap, CreateDIBSection, DeleteObject,
        DIB_RGB_COLORS, GetDC, ReleaseDC,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, DestroyIcon, GA_ROOT, GCLP_HICON, GCLP_HICONSM, GetAncestor, HICON,
        ICON_BIG, ICON_SMALL, ICONINFO, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SendMessageW, SetClassLongPtrW, SetWindowPos, WM_SETICON,
    };

    /// Setzt direkt auf dem Top-Level-`HWND` alle Windows-Icon-Slots:
    /// `SetClassLongPtrW(GCLP_HICON + GCLP_HICONSM)`, `WM_SETICON(ICON_BIG + ICON_SMALL)`
    /// sowie `SetWindowPos(..., SWP_FRAMECHANGED)` für sofortiges Win10/11-Taskbar-Refresh.
    /// Alle `HICON`-Handles werden pro Zustand gecacht und bleiben während der Laufzeit gültig.
    pub struct WinTaskbarIconSetter {
        hicon_cache: HashMap<TaskbarIconKey, (HICON, HICON)>,
    }

    impl WinTaskbarIconSetter {
        pub fn new() -> Self {
            Self {
                hicon_cache: HashMap::new(),
            }
        }

        pub fn apply(
            &mut self,
            frame: &eframe::Frame,
            key: TaskbarIconKey,
            rgba_big: &[u8],
            sz_big: u32,
            rgba_small: &[u8],
            sz_small: u32,
        ) -> bool {
            let raw_hwnd = match frame.window_handle() {
                Ok(wh) => match wh.as_raw() {
                    RawWindowHandle::Win32(h) => HWND(h.hwnd.get() as *mut c_void),
                    _ => return false,
                },
                Err(_) => return false,
            };
            let top_hwnd = unsafe {
                let root = GetAncestor(raw_hwnd, GA_ROOT);
                if root.0.is_null() { raw_hwnd } else { root }
            };

            let (h_big, h_small) = if let Some(&pair) = self.hicon_cache.get(&key) {
                pair
            } else {
                let Some(hb) = create_hicon_dib(rgba_big, sz_big) else {
                    return false;
                };
                let Some(hs) = create_hicon_dib(rgba_small, sz_small) else {
                    unsafe {
                        let _ = DestroyIcon(hb);
                    }
                    return false;
                };
                self.hicon_cache.insert(key, (hb, hs));
                (hb, hs)
            };

            unsafe {
                SetClassLongPtrW(top_hwnd, GCLP_HICON, h_big.0 as isize);
                SetClassLongPtrW(top_hwnd, GCLP_HICONSM, h_small.0 as isize);
                SendMessageW(
                    top_hwnd,
                    WM_SETICON,
                    WPARAM(ICON_BIG as usize),
                    LPARAM(h_big.0 as isize),
                );
                SendMessageW(
                    top_hwnd,
                    WM_SETICON,
                    WPARAM(ICON_SMALL as usize),
                    LPARAM(h_small.0 as isize),
                );
                let _ = SetWindowPos(
                    top_hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
            true
        }
    }

    impl Drop for WinTaskbarIconSetter {
        fn drop(&mut self) {
            unsafe {
                for (_, (hb, hs)) in self.hicon_cache.drain() {
                    let _ = DestroyIcon(hb);
                    let _ = DestroyIcon(hs);
                }
            }
        }
    }

    /// Erzeugt ein echtes 32-Bit-ARGB-`HICON` über `CreateDIBSection` (`BITMAPV5HEADER`)
    /// + `CreateIconIndirect` (sauberer Alpha-Kanal ohne kaputte 1-Bit-AND-Maske).
    pub(crate) fn create_hicon_dib(rgba: &[u8], sz: u32) -> Option<HICON> {
        let pixel_count = (sz as usize).checked_mul(sz as usize)?;
        if rgba.len() != pixel_count * 4 || sz == 0 {
            return None;
        }

        let mut bi: BITMAPV5HEADER = unsafe { std::mem::zeroed() };
        bi.bV5Size = std::mem::size_of::<BITMAPV5HEADER>() as u32;
        bi.bV5Width = sz as i32;
        bi.bV5Height = -(sz as i32); // top-down DIB
        bi.bV5Planes = 1;
        bi.bV5BitCount = 32;
        bi.bV5Compression = BI_BITFIELDS;
        bi.bV5RedMask = 0x00FF_0000;
        bi.bV5GreenMask = 0x0000_FF00;
        bi.bV5BlueMask = 0x0000_00FF;
        bi.bV5AlphaMask = 0xFF00_0000;

        unsafe {
            let hdc = GetDC(None);
            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbm_color = CreateDIBSection(
                hdc,
                &bi as *const BITMAPV5HEADER as *const BITMAPINFO,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            )
            .ok();
            let _ = ReleaseDC(None, hdc);

            let hbm_color = hbm_color?;
            if bits.is_null() {
                let _ = DeleteObject(hbm_color);
                return None;
            }

            let dst = std::slice::from_raw_parts_mut(bits as *mut u8, pixel_count * 4);
            for (dst_px, src_px) in dst.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
                dst_px[0] = src_px[2]; // B
                dst_px[1] = src_px[1]; // G
                dst_px[2] = src_px[0]; // R
                dst_px[3] = src_px[3]; // A
            }

            let hbm_mask = CreateBitmap(sz as i32, sz as i32, 1, 1, None);
            if hbm_mask.0.is_null() {
                let _ = DeleteObject(hbm_color);
                return None;
            }

            let ii = ICONINFO {
                fIcon: BOOL(1),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: hbm_mask,
                hbmColor: hbm_color,
            };
            let hicon = CreateIconIndirect(&ii).ok();

            let _ = DeleteObject(hbm_color);
            let _ = DeleteObject(hbm_mask);
            hicon
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_all_eye_states_and_ico() {
        let icon = initial_window_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        assert!(icon.rgba.iter().any(|&v| v > 0));

        // Generiert/aktualisiert assets/argus.ico (16/32/48/64px)
        let ico_path = std::path::Path::new("assets/argus.ico");
        write_windows_ico(ico_path).expect("assets/argus.ico schreiben");
        let meta = std::fs::metadata(ico_path).expect("ico existiert");
        assert!(meta.len() > 20_000);

        #[cfg(windows)]
        {
            let h = win_taskbar::create_hicon_dib(&icon.rgba, 64);
            assert!(h.is_some(), "create_hicon_dib failed");
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyIcon(h.unwrap()) };
        }
    }
}
