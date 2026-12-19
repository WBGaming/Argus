use crate::hardware::CameraFrame;
use crate::orchestrator::hive::{FusionMode, HiveEngine};
use crate::vision::detector::{DetectedStar, detect_stars_with_margin};
use crate::vision::model_manager::{ModelManager, StarPrediction};
use crate::vision::preprocess::extract_normalized_patch;
use anyhow::Result;
use ndarray::{Array2, Array4};
use std::collections::VecDeque;
use std::time::Instant;

/// Höchstzahl gemerkter Bans (älteste fallen zuerst weg).
const MAX_BANNED_OBJECTS: usize = 128;

/// Dauerhaft gesperrtes Nicht-Stern-Objekt (z. B. Planet, Asteroid, bewegte Störung),
/// das sich aus dem starren Stern-Mesh herausbewegt hat.
#[derive(Debug, Clone)]
pub struct BannedObject {
    pub x: f32,
    pub y: f32,
    pub vx_px_per_s: f32,
    pub vy_px_per_s: f32,
    pub last_seen: Instant,
}

#[derive(Debug, Clone)]
pub struct TrackSlot {
    pub id: usize,
    /// Feste Ziel-/Lock-Position dieses Sterns im Vollbild (Subpixel)
    pub anchor_x: f32,
    pub anchor_y: f32,
    /// Aktuelles ganzzahliges ROI-Zentrum (wandert nur nach, wenn Drift > 2.5 px)
    pub roi_x: f32,
    pub roi_y: f32,
    /// Ringpuffer der letzten `seq_len` normalisierten Patches
    pub history: VecDeque<Vec<f32>>,
    /// Letzte globale Vorhersage von ArgusNet
    pub pred_x: f32,
    pub pred_y: f32,
    pub sigma_x: f32,
    pub sigma_y: f32,
    /// Wurde dieser Slot im letzten Frame ausgeschlossen (Gating, Seeing-Spike oder Ban)?
    pub gated_out: bool,
    pub warmup_frames: usize,

    /// Pro-Stern Seeing-Modell & Konstellations-Mesh-Status
    pub banned: bool,
    pub seeing_rms_px: f32,
    pub mesh_offset_px: f32,
    /// Zeitlich gewichtete Stern-Form (EMA-Referenzpatch dieses Sterns)
    avg_patch: Vec<f32>,
    /// Langfristige Abweichung relativ zum Stern-Mesh (echte Sterne ≈ 0, Planeten driften weg)
    rel_mean_x: f32,
    rel_mean_y: f32,
    /// Lokale Seeing-Varianz dieses Sterns (px²)
    seeing_var_x: f32,
    seeing_var_y: f32,
    /// Anzahl aufeinanderfolgender Frames außerhalb des starren Stern-Meshes
    mesh_drift_frames: usize,
    /// Argus V4: Persistenter Pro-Stern-Gedächtnisvektor (bleibt über 50-500+ Frames & ROI-Shifts erhalten)
    pub memory: Vec<f32>,
    /// Wie viele gültige Frames bereits in das Gedächtnis dieses Sterns eingeflossen sind
    pub memory_frames: usize,
    /// Argus V4.1: Subpixel-zentrierte 2D-Langzeit-PSF-Karte (`psf_mean`) & 2D-Seeing-Varianzkarte (`psf_var`)
    /// Immer auf `(center, center) = ((P-1)/2, (P-1)/2)` ausgerichtet — 100% resistent gegen ROI-Shifts!
    pub psf_mean: Vec<f32>,
    pub psf_var: Vec<f32>,
    pub psf_frames: usize,
    /// Aktuelles Hive-Attention-Gewicht (0.0 .. 1.0) für die KI-X-Ray-Debug-Ansicht
    pub hive_weight: f32,
    /// Aktuelle PSF-Form-Anomalie (0.0 = sauber, >0.45 = verzerrt/Satellit/Cosmic Ray)
    pub form_anomaly: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct GuideMeasurement {
    pub frame_id: u64,
    /// Abweichung in Bogensekunden (X ≈ RA, Y ≈ DEC vor Kamera-Rotation)
    pub ra_arcsec: f32,
    pub dec_arcsec: f32,
    /// Kombinierte 1σ-Unsicherheit aus 1/σ²- oder Hive-Fusion (Bogensekunden)
    pub sigma_ra_arcsec: f32,
    pub sigma_dec_arcsec: f32,
    /// Gesendete Korrekturpulse (ms, vorzeichenbehaftet) für den PHD2-Graph
    pub pulse_ra_ms: i32,
    pub pulse_dec_ms: i32,
    pub total_slots: usize,
    pub used_slots: usize,
    pub infer_ms: f32,
}

/// Test-Time-Compute / Multipass-Strategie für Stage-1 Patch-CNN (z. B. Argus V4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InferencePassMode {
    /// Standard 1-Pass Inferenz (Default)
    #[default]
    Standard,
    /// 2-Pass Re-Centering: Bei Off-Center-Sternen (>0.65 px) wird das ROI ganzzahlig neu zentriert
    ReCenter2Pass,
    /// 4× D4-Symmetrie-TTA (0°, 90°, 180°, 270°) inkl. Epistemic-Variance-Gewichtung
    Tta4,
    /// 2-Pass Re-Centering + 4× D4-Symmetrie-TTA (High Precision)
    ReCenterTta4,
    /// 2-Pass Re-Centering + volle 8× D4-Symmetrie-TTA (4 Drehungen + 4 Spiegelungen)
    ReCenterTta8,
}

impl InferencePassMode {
    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Standard => "1×",
            Self::ReCenter2Pass => "2-Pass ReCenter",
            Self::Tta4 => "4× D4-TTA",
            Self::ReCenterTta4 => "2-Pass + 4× TTA",
            Self::ReCenterTta8 => "2-Pass + 8× TTA",
        }
    }

    pub fn uses_recenter(self) -> bool {
        matches!(
            self,
            Self::ReCenter2Pass | Self::ReCenterTta4 | Self::ReCenterTta8
        )
    }

    pub fn tta_views(self) -> usize {
        match self {
            Self::Standard | Self::ReCenter2Pass => 1,
            Self::Tta4 | Self::ReCenterTta4 => 4,
            Self::ReCenterTta8 => 8,
        }
    }
}

pub struct StarOrchestrator {
    pub slots: Vec<TrackSlot>,
    pub active: bool,
    pub fusion_mode: FusionMode,
    pub hive: HiveEngine,
    /// Stage-1 Test-Time-Compute / Multipass-Modus (Standard = 1-Pass)
    pub pass_mode: InferencePassMode,
    /// Profiling des letzten `process_frame`: Stufe-1-Inferenz und Hive-Fusion in ms
    pub last_stage1_ms: f32,
    pub last_stage2_ms: f32,

    /// Pro-Stern Seeing-Modellierung (gewichtete Form + lokale Seeing-Gewichtung)
    pub seeing_model_enabled: bool,
    /// Konstellations-Mesh-Prüfung (Planeten/Asteroiden dauerhaft ignorieren)
    pub mesh_ban_enabled: bool,
    pub mesh_ban_thresh_px: f32,
    pub banned_objects: Vec<BannedObject>,

    /// Sicherheits-Kragen (Hysterese gegen Rand-Pop-in/Pop-out):
    /// Neue Sterne nur innerhalb >= border_acquire_px; bestehende erst < border_drop_px abwerfen.
    pub border_acquire_px: f32,
    pub border_drop_px: f32,
    /// Argus V4: Wenn true (z. B. während Pause / Autofokus), wird mem_in weiter genutzt,
    /// aber mem_out NICHT zurückgeschrieben (schützt das Gedächtnis vor Defokus-Donuts!).
    pub freeze_memory: bool,
    /// Zuletzt fusionierter Konsens-Versatz in Pixeln (für KI-X-Ray-Debug-Ansicht)
    pub last_fused_dx_px: f32,
    pub last_fused_dy_px: f32,

    seq_len: usize,
    patch_size: usize,
    target_slots: usize,
    next_slot_id: usize,
}

fn median_f32(vals: &mut [f32]) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let m = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[m]
    } else {
        0.5 * (vals[m - 1] + vals[m])
    }
}

/// Berechnet das stärkste 3×3-Mittel im normalisierten Patch (trennt echte Sterne zuverlässig von reinem Wolken-Rauschen).
fn max_3x3_mean(patch: &[f32], p: usize) -> f32 {
    if p < 3 || patch.len() < p * p {
        return 0.0;
    }
    let mut best = f32::NEG_INFINITY;
    for y in 1..(p - 1) {
        for x in 1..(p - 1) {
            let mut sum = 0.0_f32;
            for dy in -1..=1isize {
                let row = ((y as isize + dy) as usize) * p;
                sum += patch[row + x - 1] + patch[row + x] + patch[row + x + 1];
            }
            let m = sum * (1.0 / 9.0);
            if m > best {
                best = m;
            }
        }
    }
    best.max(0.0)
}

/// Maximalwert im zentralen 8×8-Kern eines zentrierten Patches (für Flux-Anomalie-Guard bei Wolken/Regen/Cosmic Rays).
fn center_core_peak(patch: &[f32], p: usize) -> f32 {
    if p < 4 || patch.len() < p * p {
        return 0.0;
    }
    let lo = (p / 2).saturating_sub(4);
    let hi = (p / 2 + 4).min(p);
    let mut peak = 0.0_f32;
    for y in lo..hi {
        let row = y * p;
        for x in lo..hi {
            let v = patch[row + x];
            if v > peak {
                peak = v;
            }
        }
    }
    peak
}

/// Verschiebt einen normalisierten `(p×p)`-Stern-Patch bilinear so, dass `(local_x, local_y)`
/// exakt im Zentrum `((p-1)/2, (p-1)/2)` liegt (für V4.1 2D-PSF- & Seeing-Varianzkarten).
fn center_patch_bilinear(patch: &[f32], p: usize, local_x: f32, local_y: f32, out: &mut [f32]) {
    let center = (p as f32 - 1.0) * 0.5;
    let dx = local_x - center;
    let dy = local_y - center;
    let max_c = (p as f32) - 1.0;

    for ty in 0..p {
        let sy = ty as f32 + dy;
        let row_off = ty * p;
        if sy < 0.0 || sy > max_c {
            for tx in 0..p {
                out[row_off + tx] = 0.0;
            }
            continue;
        }
        let y0 = (sy.floor() as usize).min(p - 1);
        let y1 = (y0 + 1).min(p - 1);
        let wy = sy - y0 as f32;
        let r0 = y0 * p;
        let r1 = y1 * p;

        for tx in 0..p {
            let sx = tx as f32 + dx;
            if sx < 0.0 || sx > max_c {
                out[row_off + tx] = 0.0;
                continue;
            }
            let x0 = (sx.floor() as usize).min(p - 1);
            let x1 = (x0 + 1).min(p - 1);
            let wx = sx - x0 as f32;

            let v00 = patch[r0 + x0];
            let v10 = patch[r0 + x1];
            let v01 = patch[r1 + x0];
            let v11 = patch[r1 + x1];
            let top = v00 + (v10 - v00) * wx;
            let bot = v01 + (v11 - v01) * wx;
            out[row_off + tx] = top + (bot - top) * wy;
        }
    }
}

impl StarOrchestrator {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            active: false,
            fusion_mode: FusionMode::Classic,
            hive: HiveEngine::new("models/argus_hive.onnx"),
            pass_mode: InferencePassMode::Standard,
            last_stage1_ms: 0.0,
            last_stage2_ms: 0.0,
            seeing_model_enabled: true,
            mesh_ban_enabled: true,
            mesh_ban_thresh_px: 1.25,
            banned_objects: Vec::new(),
            border_acquire_px: 36.0,
            border_drop_px: 20.0,
            freeze_memory: false,
            last_fused_dx_px: 0.0,
            last_fused_dy_px: 0.0,
            seq_len: 8,
            patch_size: 16,
            target_slots: 0,
            next_slot_id: 1,
        }
    }

    /// Heap der Stern-Slots (Patch-Historie, PSF-Karten, Gedächtnis) und der Bann-Liste in Bytes.
    pub fn heap_bytes(&self) -> (u64, u64) {
        use crate::memstat::{deque_bytes, vec_bytes};
        let slots: u64 = vec_bytes(&self.slots)
            + self
                .slots
                .iter()
                .map(|s| {
                    deque_bytes(&s.history)
                        + s.history.iter().map(vec_bytes).sum::<u64>()
                        + vec_bytes(&s.avg_patch)
                        + vec_bytes(&s.memory)
                        + vec_bytes(&s.psf_mean)
                        + vec_bytes(&s.psf_var)
                })
                .sum::<u64>();
        (slots, vec_bytes(&self.banned_objects))
    }

    pub fn clear_banned_objects(&mut self) {
        self.banned_objects.clear();
        for slot in &mut self.slots {
            slot.banned = false;
            slot.mesh_drift_frames = 0;
        }
    }

    /// Filtert erkannte Sterne gegen die Blacklist dauerhaft gebannter Objekte (inkl. Bewegungsvorhersage).
    pub fn filter_banned_stars(&self, stars: &[DetectedStar]) -> Vec<DetectedStar> {
        if self.banned_objects.is_empty() {
            return stars.to_vec();
        }
        let now = Instant::now();
        stars
            .iter()
            .filter(|s| {
                !self.banned_objects.iter().any(|b| {
                    let dt = now.duration_since(b.last_seen).as_secs_f32().min(600.0);
                    let pred_x = b.x + b.vx_px_per_s * dt;
                    let pred_y = b.y + b.vy_px_per_s * dt;
                    let radius = (10.0 + dt * 0.25).min(45.0);
                    (s.x - pred_x).hypot(s.y - pred_y) < radius
                })
            })
            .cloned()
            .collect()
    }

    pub fn apply_dither(&mut self, dx_px: f32, dy_px: f32) {
        for slot in &mut self.slots {
            slot.anchor_x += dx_px;
            slot.anchor_y += dy_px;
            slot.mesh_drift_frames = 0;
        }
        for obj in &mut self.banned_objects {
            obj.x += dx_px;
            obj.y += dy_px;
        }
    }

    /// Setzt die Soll-Anker aller getrackten Sterne auf ihre aktuelle Position (z. B. direkt nach
    /// einem Sidereal-Phase-Re-Lock), während das komplette V4-Langzeitgedächtnis erhalten bleibt!
    pub fn rezero_anchors_to_current(&mut self) {
        for slot in &mut self.slots {
            slot.anchor_x = slot.pred_x;
            slot.anchor_y = slot.pred_y;
            slot.mesh_drift_frames = 0;
        }
    }

    /// Liefert die am besten aufgebaute 2D-PSF- & 2D-Seeing-Varianzkarte für die Live-Vorschau im Viewport.
    /// Rückgabe: `(slot_id, patch_size, psf_frames, psf_mean, psf_var)`.
    pub fn best_psf_map_preview(&self) -> Option<(usize, usize, usize, &[f32], &[f32])> {
        let expect_len = self.patch_size * self.patch_size;
        let best = self
            .slots
            .iter()
            .filter(|s| {
                !s.banned
                    && s.psf_frames > 0
                    && s.psf_mean.len() == expect_len
                    && s.psf_var.len() == expect_len
            })
            .max_by(|a, b| {
                a.psf_frames.cmp(&b.psf_frames).then_with(|| {
                    let sa = a.sigma_x + a.sigma_y;
                    let sb = b.sigma_x + b.sigma_y;
                    sb.total_cmp(&sa)
                })
            })?;
        Some((
            best.id,
            self.patch_size,
            best.psf_frames,
            &best.psf_mean,
            &best.psf_var,
        ))
    }

    /// Liefert die 2D-PSF- & 2D-Seeing-Varianzkarte für einen gezielt ausgewählten Slot.
    pub fn psf_map_preview_for_slot(
        &self,
        slot_id: usize,
    ) -> Option<(usize, usize, usize, &[f32], &[f32])> {
        let expect_len = self.patch_size * self.patch_size;
        let slot = self.slots.iter().find(|s| {
            s.id == slot_id
                && !s.banned
                && s.psf_frames > 0
                && s.psf_mean.len() == expect_len
                && s.psf_var.len() == expect_len
        })?;
        Some((
            slot.id,
            self.patch_size,
            slot.psf_frames,
            &slot.psf_mean,
            &slot.psf_var,
        ))
    }

    /// Seitenlänge der Modell-Patches (und damit der PSF-Karten) in Pixeln.
    pub fn patch_size(&self) -> usize {
        self.patch_size
    }

        pub fn slot_by_id(&self, slot_id: usize) -> Option<&TrackSlot> {
        self.slots.iter().find(|s| s.id == slot_id)
    }

    /// Fügt einen vom Nutzer gewählten Stern direkt in den laufenden Schwarm hinzu.
    pub fn add_manual_star(&mut self, x: f32, y: f32, snr: f32) -> Option<usize> {
        if !self.active {
            return None;
        }
        // Prüfen, ob an dieser Position schon ein aktiver Slot sitzt
        if let Some(existing) = self
            .slots
            .iter()
            .find(|s| (s.pred_x - x).hypot(s.pred_y - y) < 12.0)
        {
            return Some(existing.id);
        }
        let cand = DetectedStar {
            x,
            y,
            peak: 0.0,
            snr,
            elongation: 1.0,
        };
        let slot = self.make_slot(&cand);
        let id = slot.id;
        self.slots.push(slot);
        self.target_slots = self.target_slots.max(self.slots.len());
        Some(id)
    }

    /// Entfernt einen Stern per Nutzer-Aktion aus dem Schwarm (optional inkl. dauerhaftem Ignorieren).
    pub fn remove_slot(&mut self, slot_id: usize, also_ban: bool) -> bool {
        let Some(pos) = self.slots.iter().position(|s| s.id == slot_id) else {
            return false;
        };
        let removed = self.slots.remove(pos);
        if also_ban {
            self.banned_objects.push(BannedObject {
                x: removed.pred_x,
                y: removed.pred_y,
                vx_px_per_s: 0.0,
                vy_px_per_s: 0.0,
                last_seen: Instant::now(),
            });
        }
        if self.target_slots > self.slots.len() {
            self.target_slots = self.slots.len();
        }
        true
    }

    pub fn stop(&mut self) {
        self.active = false;
        self.slots.clear();
        self.target_slots = 0;
        self.next_slot_id = 1;
    }

    fn make_slot(&mut self, s: &DetectedStar) -> TrackSlot {
        let id = self.next_slot_id;
        self.next_slot_id += 1;
        TrackSlot {
            id,
            anchor_x: s.x,
            anchor_y: s.y,
            roi_x: s.x,
            roi_y: s.y,
            history: VecDeque::with_capacity(self.seq_len),
            pred_x: s.x,
            pred_y: s.y,
            sigma_x: 0.3,
            sigma_y: 0.3,
            gated_out: false,
            warmup_frames: 0,
            banned: false,
            seeing_rms_px: 0.12,
            mesh_offset_px: 0.0,
            avg_patch: Vec::new(),
            rel_mean_x: 0.0,
            rel_mean_y: 0.0,
            seeing_var_x: 0.015,
            seeing_var_y: 0.015,
            mesh_drift_frames: 0,
            memory: Vec::new(),
            memory_frames: 0,
            psf_mean: Vec::new(),
            psf_var: Vec::new(),
            psf_frames: 0,
            hive_weight: 0.0,
            form_anomaly: 0.0,
        }
    }

    /// Sperrt die übergebenen Sterne als Multi-Star-Tracking-Pool (ignoriert dauerhaft gebannte Objekte).
    pub fn lock_stars(&mut self, stars: &[DetectedStar], seq_len: usize, patch_size: usize) {
        self.seq_len = seq_len.max(1);
        self.patch_size = patch_size.max(8);
        let clean_stars = self.filter_banned_stars(stars);
        self.next_slot_id = 1;
        self.target_slots = clean_stars.len();

        let mut new_slots = Vec::with_capacity(clean_stars.len());
        for s in &clean_stars {
            new_slots.push(self.make_slot(s));
        }
        self.slots = new_slots;
        self.active = !self.slots.is_empty();
    }

    /// Kontinuierliche subpixel-genaue Anker-Verschiebung (Lock-Shift) für
    /// Differential-Flexure-Kompensation (oder Kometen-Tracking), ohne das V4-PSF-Gedächtnis zu löschen.
    pub fn apply_lock_shift(&mut self, dx_px: f32, dy_px: f32) {
        if !dx_px.is_finite() || !dy_px.is_finite() {
            return;
        }
        for slot in &mut self.slots {
            slot.anchor_x += dx_px;
            slot.anchor_y += dy_px;
            // ROI folgt weich mit, damit der Stern bei stundenlanger Belichtung nicht aus dem Patch wandert
            if (slot.anchor_x - slot.roi_x).abs() > 2.5 {
                slot.roi_x = slot.anchor_x;
            }
            if (slot.anchor_y - slot.roi_y).abs() > 2.5 {
                slot.roi_y = slot.anchor_y;
            }
        }
    }

    /// Sicherheits-Kragen mit Hysterese:
    /// 1) Wirft Slots ab, deren ROI in den äußeren Randkragen (< border_drop_px) gewandert ist.
    /// 2) Füllt fehlende Slots (< target_slots) automatisch mit frischen Sternen aus dem
    ///    sicheren Innenbereich (>= border_acquire_px) auf — bestehende Sterne behalten ihr
    ///    komplettes Langzeitgedächtnis!
    fn maintain_border_collar(&mut self, frame: &CameraFrame, patch_size: usize) {
        let w = frame.width as f32;
        let h = frame.height as f32;
        let drop_m = self
            .border_drop_px
            .max((patch_size as f32) * 0.65)
            .min(w * 0.2)
            .min(h * 0.2);

        // Gebannte Slots fliegen raus: das Objekt steht bereits in `banned_objects` und wird nicht
        // wieder aufgenommen. Blieben sie stehen, käme für jeden Bann ein neuer Slot dazu und der
        // Schwarm (samt ONNX-Batch und Speicher) wüchse ohne Grenze.
        self.slots.retain(|slot| {
            !slot.banned
                && slot.roi_x >= drop_m
                && slot.roi_x <= w - drop_m
                && slot.roi_y >= drop_m
                && slot.roi_y <= h - drop_m
        });

        let active_ok = self.slots.len();
        if self.target_slots > 0 && active_ok < self.target_slots && frame.width > 96 && frame.height > 96 {
            let acquire_m = (self.border_acquire_px.max(drop_m + 12.0)) as usize;
            let detected = detect_stars_with_margin(frame, self.target_slots + 10, acquire_m);
            let clean = self.filter_banned_stars(&detected);
            let min_dist2 = 26.0_f32 * 26.0_f32;
            let mut need = self.target_slots.saturating_sub(active_ok);

            for cand in clean {
                if need == 0 {
                    break;
                }
                let overlaps = self.slots.iter().any(|s| {
                    let dx = s.roi_x - cand.x;
                    let dy = s.roi_y - cand.y;
                    dx * dx + dy * dy < min_dist2
                });
                if !overlaps {
                    let slot = self.make_slot(&cand);
                    self.slots.push(slot);
                    need -= 1;
                }
            }
        }
    }

    /// Führt Stage-1 CNN (Stateless V1-V3 oder Stateful V4), Sicherheits-Kragen,
    /// Pro-Stern-Seeing-Modell, Mesh-Anomalie-Erkennung und Stage-2 Fusion aus.
    pub fn process_frame(
        &mut self,
        frame: &CameraFrame,
        model_mgr: &mut ModelManager,
        plate_scale: f64,
    ) -> Result<Option<GuideMeasurement>> {
        self.last_stage1_ms = 0.0;
        self.last_stage2_ms = 0.0;
        if !self.active || !model_mgr.is_loaded() {
            return Ok(None);
        }

        let manifest = match model_mgr.active_manifest() {
            Some(m) => m.clone(),
            None => return Ok(None),
        };
        let uses_psf_map = manifest.uses_psf_map;
        let is_stateful = !uses_psf_map && manifest.stateful && manifest.memory_dim > 0;
        let mem_dim = manifest.memory_dim;
        let p = self.patch_size;

        // Rand-Sicherheitskragen prüfen & ggf. sanft aus dem Innenbereich nachfüllen
        self.maintain_border_collar(frame, p);
        if self.slots.is_empty() {
            return Ok(None);
        }

        let n = self.slots.len();
        let t_len = if is_stateful { 1 } else { self.seq_len };

        let mut origins = Vec::with_capacity(n);
        let mut patch_peak_3x3 = vec![0.0_f32; n];
        let mut current_norms: Vec<Vec<f32>> = if uses_psf_map {
            Vec::with_capacity(n)
        } else {
            Vec::new()
        };
        let mut patch_distortions = vec![0.0_f32; n];
        let mut batch = Array4::<f32>::zeros((n, t_len, p, p));
        let mut mem_in = if is_stateful {
            Some(Array2::<f32>::zeros((n, mem_dim)))
        } else {
            None
        };
        let mut psf_map_in = if uses_psf_map {
            Some(Array4::<f32>::zeros((n, 2, p, p)))
        } else {
            None
        };

        for (i, slot) in self.slots.iter_mut().enumerate() {
            let (x0, y0, norm) = extract_normalized_patch(frame, slot.roi_x, slot.roi_y, p);
            origins.push((x0 as f32, y0 as f32));
            patch_peak_3x3[i] = max_3x3_mean(&norm, p);
            if uses_psf_map {
                current_norms.push(norm.clone());
            }

            // Pro-Stern gewichtetes Langzeit-Patch-Modell (relative Form-Abweichung pro Stern)
            if self.seeing_model_enabled && !slot.banned {
                if slot.avg_patch.len() != norm.len() {
                    slot.avg_patch = norm.clone();
                } else {
                    let mut diff_sq = 0.0_f32;
                    let mut ref_sq = 1e-4_f32;
                    for (cur, avg) in norm.iter().zip(slot.avg_patch.iter_mut()) {
                        let d = *cur - *avg;
                        diff_sq += d * d;
                        ref_sq += (*avg) * (*avg);
                        *avg = *avg * 0.92 + *cur * 0.08;
                    }
                    patch_distortions[i] = (diff_sq / ref_sq).sqrt();
                }
            }

            slot.warmup_frames += 1;

            if is_stateful {
                // Argus V4.0: nur aktuelles Einzelbild [1, P, P] + persistenter Gedächtnisvektor [D]
                for y in 0..p {
                    let row_off = y * p;
                    for x in 0..p {
                        batch[[i, 0, y, x]] = norm[row_off + x];
                    }
                }
                if slot.memory.len() != mem_dim {
                    slot.memory.clear();
                    slot.memory.resize(mem_dim, 0.0);
                    slot.memory_frames = 0;
                }
                if let Some(ref mut m_in) = mem_in {
                    for d in 0..mem_dim {
                        m_in[[i, d]] = slot.memory[d];
                    }
                }
            } else {
                // Stateless V1–V3 oder V4.1 Seeing-Map: Ringpuffer der letzten seq_len Frames
                if slot.history.is_empty() {
                    for _ in 0..t_len {
                        slot.history.push_back(norm.clone());
                    }
                } else {
                    if slot.history.len() >= t_len {
                        slot.history.pop_front();
                    }
                    slot.history.push_back(norm);
                }

                for (t, patch) in slot.history.iter().enumerate() {
                    for y in 0..p {
                        let row_off = y * p;
                        for x in 0..p {
                            batch[[i, t, y, x]] = patch[row_off + x];
                        }
                    }
                }

                if let Some(ref mut pm) = psf_map_in {
                    if slot.psf_frames > 0 && slot.psf_mean.len() == p * p && slot.psf_var.len() == p * p {
                        for y in 0..p {
                            let row_off = y * p;
                            for x in 0..p {
                                let k = row_off + x;
                                pm[[i, 0, y, x]] = slot.psf_mean[k];
                                pm[[i, 1, y, x]] = slot.psf_var[k].max(0.0).sqrt();
                            }
                        }
                    }
                }
            }
        }

        // Stage 1: Gebatchter ONNX-Aufruf für alle Sterne gleichzeitig (inkl. optionalem Multipass / D4-TTA)
        let (preds, mem_out_opt, mut infer_ms) = if is_stateful {
            let (p_vec, m_out, ms) =
                model_mgr.infer_stateful_batch(&batch, mem_in.as_ref().unwrap())?;
            (p_vec, Some(m_out), ms)
        } else {
            let pass_mode = self.pass_mode;
            let mut total_ms = 0.0_f32;
            let mut work_batch = batch;
            let mut pass1_preds: Option<Vec<StarPrediction>> = None;

            // Pass 1 (für Standard, ReCenter2Pass, ReCenterTta4, ReCenterTta8)
            if pass_mode == InferencePassMode::Standard || pass_mode.uses_recenter() {
                let (p1, ms1) = if uses_psf_map {
                    model_mgr.infer_psf_map_batch(&work_batch, psf_map_in.as_ref().unwrap())?
                } else {
                    model_mgr.infer_batch(&work_batch)?
                };
                total_ms += ms1;
                pass1_preds = Some(p1);
            }

            // Optionales 2-Pass Integer-Re-Centering (verlustfrei ohne Interpolations-Blur!)
            let mut recentered_indices: Vec<usize> = Vec::new();
            if pass_mode.uses_recenter() {
                if let Some(ref p1) = pass1_preds {
                    let center = (p as f32 - 1.0) * 0.5;
                    let mut shifted_tmp = vec![0.0_f32; p * p];
                    for (i, pred) in p1.iter().enumerate() {
                        let dx_c = pred.x - center;
                        let dy_c = pred.y - center;
                        if !dx_c.is_finite() || !dy_c.is_finite() {
                            continue;
                        }
                        if dx_c.abs() > 0.65 || dy_c.abs() > 0.65 {
                            let sx = (dx_c.round() as isize).clamp(-6, 6);
                            let sy = (dy_c.round() as isize).clamp(-6, 6);
                            if sx == 0 && sy == 0 {
                                continue;
                            }
                            let new_cx = self.slots[i].roi_x + sx as f32;
                            let new_cy = self.slots[i].roi_y + sy as f32;
                            let (nx0, ny0, new_norm) =
                                extract_normalized_patch(frame, new_cx, new_cy, p);
                            let real_sx = nx0 as isize - origins[i].0.round() as isize;
                            let real_sy = ny0 as isize - origins[i].1.round() as isize;
                            if real_sx == 0 && real_sy == 0 {
                                continue;
                            }
                            origins[i] = (nx0 as f32, ny0 as f32);
                            if uses_psf_map && i < current_norms.len() {
                                current_norms[i] = new_norm.clone();
                            }
                            // Historie t = 0..t_len-1 ganzzahlig mitverschieben, aktuelles Frame t = t_len-1 aus echtem Sensorbild
                            for t in 0..t_len.saturating_sub(1) {
                                if let Some(h_patch) = self.slots[i].history.get(t) {
                                    shift_patch_integer(h_patch, p, real_sx, real_sy, &mut shifted_tmp);
                                    for y in 0..p {
                                        let row = y * p;
                                        for x in 0..p {
                                            work_batch[[i, t, y, x]] = shifted_tmp[row + x];
                                        }
                                    }
                                }
                            }
                            let last_t = t_len - 1;
                            for y in 0..p {
                                let row = y * p;
                                for x in 0..p {
                                    work_batch[[i, last_t, y, x]] = new_norm[row + x];
                                }
                            }
                            recentered_indices.push(i);
                        }
                    }
                }
            }

            let tta_k = pass_mode.tta_views();
            let final_preds = if tta_k > 1 {
                // Smart Reuse: Für Sterne, die NICHT neu zentriert wurden, existiert k=0 bereits aus Pass 1!
                // Dadurch sparen wir ~20% Rechenzeit ohne jeglichen Genauigkeitsverlust.
                let mut is_recentered = vec![false; n];
                for &idx in &recentered_indices {
                    is_recentered[idx] = true;
                }
                let have_p1 = pass1_preds.is_some();

                // Liste der tatsächlich zu rechnenden (star_idx, k) Jobs aufbauen
                let mut jobs: Vec<(usize, usize)> = Vec::with_capacity(n * tta_k);
                for i in 0..n {
                    let k_start = if have_p1 && !is_recentered[i] { 1 } else { 0 };
                    for k in k_start..tta_k {
                        jobs.push((i, k));
                    }
                }

                let m = jobs.len();
                let mut tta_batch = Array4::<f32>::zeros((m, t_len, p, p));
                let mut tta_psf = if uses_psf_map {
                    Some(Array4::<f32>::zeros((m, 2, p, p)))
                } else {
                    None
                };
                for (b_idx, &(i, k)) in jobs.iter().enumerate() {
                    for t in 0..t_len {
                        for y in 0..p {
                            for x in 0..p {
                                let (sy, sx) = d4_src_coords(y, x, p, k);
                                tta_batch[[b_idx, t, y, x]] = work_batch[[i, t, sy, sx]];
                            }
                        }
                    }
                    if let (Some(dst_pm), Some(src_pm)) =
                        (tta_psf.as_mut(), psf_map_in.as_ref())
                    {
                        for c in 0..2 {
                            for y in 0..p {
                                for x in 0..p {
                                    let (sy, sx) = d4_src_coords(y, x, p, k);
                                    dst_pm[[b_idx, c, y, x]] = src_pm[[i, c, sy, sx]];
                                }
                            }
                        }
                    }
                }

                let (raw_tta, ms_tta) = if m > 0 {
                    if uses_psf_map {
                        model_mgr.infer_psf_map_batch(&tta_batch, tta_psf.as_ref().unwrap())?
                    } else {
                        model_mgr.infer_batch(&tta_batch)?
                    }
                } else {
                    (Vec::new(), 0.0)
                };
                total_ms += ms_tta;

                // Invertierte Vorhersagen pro Stern sammeln (inkl. wiederverwendetem k=0 aus Pass 1)
                let mut per_star: Vec<Vec<StarPrediction>> =
                    vec![Vec::with_capacity(tta_k); n];
                if let Some(ref p1) = pass1_preds {
                    for i in 0..n {
                        if !is_recentered[i] {
                            per_star[i].push(p1[i]);
                        }
                    }
                }
                for (b_idx, &(i, k)) in jobs.iter().enumerate() {
                    per_star[i].push(d4_invert_pred(raw_tta[b_idx], p, k));
                }

                let mut fused = Vec::with_capacity(n);
                for inv_preds in &per_star {
                    let count = inv_preds.len().max(1) as f32;
                    let mut wx_sum = 0.0_f32;
                    let mut wy_sum = 0.0_f32;
                    let mut x_acc = 0.0_f32;
                    let mut y_acc = 0.0_f32;
                    let mut sx_acc = 0.0_f32;
                    let mut sy_acc = 0.0_f32;

                    for p_inv in inv_preds {
                        let sx = p_inv.sigma_x.max(0.02);
                        let sy = p_inv.sigma_y.max(0.02);
                        let wx = 1.0 / (sx * sx);
                        let wy = 1.0 / (sy * sy);
                        wx_sum += wx;
                        wy_sum += wy;
                        x_acc += p_inv.x * wx;
                        y_acc += p_inv.y * wy;
                        sx_acc += sx;
                        sy_acc += sy;
                    }
                    let mean_x = x_acc / wx_sum.max(1e-6);
                    let mean_y = y_acc / wy_sum.max(1e-6);
                    let mean_sx = sx_acc / count;
                    let mean_sy = sy_acc / count;

                    // Epistemic Variance über die K Drehungen/Spiegelungen:
                    // Einigkeit -> minimale Unsicherheit; Cosmic Ray/Artefakt -> Sigma steigt automatisch!
                    let mut var_x = 0.0_f32;
                    let mut var_y = 0.0_f32;
                    for p_inv in inv_preds {
                        let dx = p_inv.x - mean_x;
                        let dy = p_inv.y - mean_y;
                        var_x += dx * dx;
                        var_y += dy * dy;
                    }
                    var_x /= count;
                    var_y /= count;

                    fused.push(StarPrediction {
                        x: mean_x,
                        y: mean_y,
                        sigma_x: (mean_sx * mean_sx + var_x).sqrt(),
                        sigma_y: (mean_sy * mean_sy + var_y).sqrt(),
                    });
                }
                fused
            } else if pass_mode == InferencePassMode::ReCenter2Pass && !recentered_indices.is_empty()
            {
                // Nur die tatsächlich verschobenen Sterne im 2. Pass neu bewerten
                let m = recentered_indices.len();
                let mut sub_batch = Array4::<f32>::zeros((m, t_len, p, p));
                let mut sub_psf = if uses_psf_map {
                    Some(Array4::<f32>::zeros((m, 2, p, p)))
                } else {
                    None
                };
                for (j, &orig_i) in recentered_indices.iter().enumerate() {
                    for t in 0..t_len {
                        for y in 0..p {
                            for x in 0..p {
                                sub_batch[[j, t, y, x]] = work_batch[[orig_i, t, y, x]];
                            }
                        }
                    }
                    if let (Some(dst_pm), Some(src_pm)) = (sub_psf.as_mut(), psf_map_in.as_ref()) {
                        for c in 0..2 {
                            for y in 0..p {
                                for x in 0..p {
                                    dst_pm[[j, c, y, x]] = src_pm[[orig_i, c, y, x]];
                                }
                            }
                        }
                    }
                }
                let (p2, ms2) = if uses_psf_map {
                    model_mgr.infer_psf_map_batch(&sub_batch, sub_psf.as_ref().unwrap())?
                } else {
                    model_mgr.infer_batch(&sub_batch)?
                };
                total_ms += ms2;
                let mut merged = pass1_preds.unwrap();
                for (j, &orig_i) in recentered_indices.iter().enumerate() {
                    merged[orig_i] = p2[j];
                }
                merged
            } else {
                pass1_preds.unwrap()
            };

            (final_preds, None, total_ms)
        };
        self.last_stage1_ms = infer_ms;

        for (i, (slot, (pred, &(ox, oy)))) in self
            .slots
            .iter_mut()
            .zip(preds.iter().zip(origins.iter()))
            .enumerate()
        {
            slot.pred_x = ox + pred.x;
            slot.pred_y = oy + pred.y;
            slot.sigma_x = pred.sigma_x.max(0.02);
            slot.sigma_y = pred.sigma_y.max(0.02);
            // Kugelsicherer Wolken-/Sternverlust-Detektor:
            // Auf reinem Hintergrundrauschen + CMOS-Banding liegt max_3x3_mean bei ~0.25..0.44;
            // echte Leitsterne liegen deutlich darüber oder haben sehr kleines KI-Sigma!
            let cloud_lost = patch_peak_3x3[i] < 0.42
                || (patch_peak_3x3[i] < 0.56 && slot.sigma_x.max(slot.sigma_y) > 1.05);
            slot.gated_out = slot.banned || cloud_lost;
        }

        // Multi-Star-Blackout-Schutz: Wenn bei >=5 gelockten Sternen weniger als 25% (mind. 3)
        // Sterne sichtbar bleiben, niemals 1-2 zufälligen Rausch-/Cosmic-Ray-Blips glauben ->
        // sofort sauber `Ok(None)` liefern, damit Blind-PPEC+Drift-Coasting übernimmt!
        let unbanned_total = self.slots.iter().filter(|s| !s.banned).count();
        let visible_now = self.slots.iter().filter(|s| !s.banned && !s.gated_out).count();
        let min_needed = if unbanned_total >= 5 {
            ((unbanned_total + 3) / 4).max(3)
        } else {
            1
        };
        if visible_now < min_needed {
            return Ok(None);
        }

        // Referenz-Versatz der bereits etablierten Sterne bestimmen, damit neu nachgefüllte
        // Sterne (warmup_frames == 1) exakt auf den bestehenden Leit-Anker ausgerichtet werden!
        let mut est_dxs = Vec::with_capacity(n);
        let mut est_dys = Vec::with_capacity(n);
        for slot in &self.slots {
            if !slot.banned && slot.warmup_frames > 1 {
                est_dxs.push(slot.pred_x - slot.anchor_x);
                est_dys.push(slot.pred_y - slot.anchor_y);
            }
        }
        let ref_dx = if est_dxs.is_empty() {
            0.0
        } else {
            median_f32(&mut est_dxs)
        };
        let ref_dy = if est_dys.is_empty() {
            0.0
        } else {
            median_f32(&mut est_dys)
        };

        for slot in &mut self.slots {
            if slot.warmup_frames == 1 {
                slot.anchor_x = slot.pred_x - ref_dx;
                slot.anchor_y = slot.pred_y - ref_dy;
            }
        }

        // Konstellations-Mesh: robuster Median-Versatz aller nicht-gebannten Sterne
        let mut dxs = Vec::with_capacity(n);
        let mut dys = Vec::with_capacity(n);
        for slot in &self.slots {
            if !slot.banned {
                dxs.push(slot.pred_x - slot.anchor_x);
                dys.push(slot.pred_y - slot.anchor_y);
            }
        }
        let med_dx = median_f32(&mut dxs);
        let med_dy = median_f32(&mut dys);
        let active_count = dxs.len();

        // Median der Form-Abweichung -> bei 0.3s Kurzbelichtung wird Grundrauschen nicht pauschal bestraft
        let mut dist_tmp = patch_distortions.clone();
        let med_form_dist = median_f32(&mut dist_tmp).max(0.25);

        // Pro-Stern Seeing-Modell + Konstellations-Mesh-Banning
        let mut eff_sx = vec![0.05_f32; n];
        let mut eff_sy = vec![0.05_f32; n];
        let mut newly_banned = Vec::new();
        let dt_s = frame.exposure_s.max(0.05) as f32;

        for (i, slot) in self.slots.iter_mut().enumerate() {
            slot.hive_weight = 0.0;
            slot.form_anomaly = ((patch_distortions[i] / med_form_dist) - 1.0).clamp(0.0, 3.0);
            let dx = slot.pred_x - slot.anchor_x;
            let dy = slot.pred_y - slot.anchor_y;
            let rel_x = dx - med_dx;
            let rel_y = dy - med_dy;

            if active_count >= 4 && !slot.banned {
                let ex_x = rel_x - slot.rel_mean_x;
                let ex_y = rel_y - slot.rel_mean_y;

                slot.rel_mean_x = slot.rel_mean_x * 0.94 + rel_x * 0.06;
                slot.rel_mean_y = slot.rel_mean_y * 0.94 + rel_y * 0.06;
                slot.seeing_var_x =
                    (slot.seeing_var_x * 0.95 + (ex_x * ex_x).min(2.5) * 0.05).clamp(0.0008, 1.5);
                slot.seeing_var_y =
                    (slot.seeing_var_y * 0.95 + (ex_y * ex_y).min(2.5) * 0.05).clamp(0.0008, 1.5);
                slot.seeing_rms_px = (slot.seeing_var_x + slot.seeing_var_y).sqrt();
                slot.mesh_offset_px = slot.rel_mean_x.hypot(slot.rel_mean_y);

                // 1) Mesh-Anomalie: Bewegt sich dieses Objekt anhaltend aus dem starren Sternfeld?
                if self.mesh_ban_enabled && slot.warmup_frames >= 12 {
                    if slot.mesh_offset_px > self.mesh_ban_thresh_px {
                        slot.mesh_drift_frames += 1;
                        if slot.mesh_drift_frames >= 8 {
                            slot.banned = true;
                            slot.gated_out = true;
                            let speed_scale = 1.0 / (dt_s * 12.0).max(1.0);
                            newly_banned.push(BannedObject {
                                x: slot.pred_x,
                                y: slot.pred_y,
                                vx_px_per_s: slot.rel_mean_x * speed_scale,
                                vy_px_per_s: slot.rel_mean_y * speed_scale,
                                last_seen: Instant::now(),
                            });
                        }
                    } else {
                        slot.mesh_drift_frames = slot.mesh_drift_frames.saturating_sub(1);
                    }
                }

                // 2) Pro-Stern Seeing-Gewichtung: nur überdurchschnittlich gestörte Sterne dämpfen
                if self.seeing_model_enabled && !slot.banned {
                    let loc_sx = slot.seeing_var_x.sqrt().max(0.04);
                    let loc_sy = slot.seeing_var_y.sqrt().max(0.04);
                    let z_loc = (ex_x / loc_sx).hypot(ex_y / loc_sy);

                    if z_loc > 3.6 {
                        slot.gated_out = true;
                    }
                    let spike_penalty = if z_loc > 1.8 {
                        1.0 + (z_loc - 1.8) * 1.25
                    } else {
                        1.0
                    };
                    let form_ratio = (patch_distortions[i] / med_form_dist).max(1.0);
                    let form_penalty = (1.0 + (form_ratio - 1.25).max(0.0) * 1.2).clamp(1.0, 2.2);

                    eff_sx[i] = slot.sigma_x.hypot(loc_sx * 0.25) * spike_penalty * form_penalty;
                    eff_sy[i] = slot.sigma_y.hypot(loc_sy * 0.25) * spike_penalty * form_penalty;
                } else {
                    eff_sx[i] = slot.sigma_x;
                    eff_sy[i] = slot.sigma_y;
                }
            } else {
                eff_sx[i] = slot.sigma_x;
                eff_sy[i] = slot.sigma_y;
            }
        }
        self.banned_objects.extend(newly_banned);
        // Obergrenze: auf Rauschen (Kappe drauf, Wolken) entstehen laufend neue Bans, die das
        // Aufräumen langsamer Objekte nie erreicht. Die ältesten Einträge fallen zuerst weg.
        if self.banned_objects.len() > MAX_BANNED_OBJECTS {
            let excess = self.banned_objects.len() - MAX_BANNED_OBJECTS;
            self.banned_objects.drain(..excess);
        }

        let valid_indices: Vec<usize> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| if !s.banned && !s.gated_out { Some(i) } else { None })
            .collect();

        if valid_indices.is_empty() {
            return Ok(None);
        }

        // Stage 2: Fusion — Argus Hive V2 (12 Features) / V1 (7 Features) ODER Klassisch (1/σ² + 3.2σ-Gating)
        let (final_dx, final_dy, sig_x_px, sig_y_px, used_slots) =
            if self.fusion_mode == FusionMode::Hive && self.hive.is_loaded() {
                let half_w = (frame.width as f32 * 0.5).max(1.0);
                let half_h = (frame.height as f32 * 0.5).max(1.0);
                let nv = valid_indices.len();
                let fdim = self.hive.feature_dim;
                let mut feats = Vec::with_capacity(nv * fdim);

                for &idx in &valid_indices {
                    let slot = &self.slots[idx];
                    let dx = slot.pred_x - slot.anchor_x;
                    let dy = slot.pred_y - slot.anchor_y;
                    let log_sx = eff_sx[idx].max(1e-3).ln();
                    let log_sy = eff_sy[idx].max(1e-3).ln();
                    let nx = (slot.anchor_x / half_w) - 1.0;
                    let ny = (slot.anchor_y / half_h) - 1.0;
                    let r_edge = nx.hypot(ny);
                    if fdim >= 12 {
                        let psf_mat = if uses_psf_map {
                            (slot.psf_frames as f32 / 40.0).clamp(0.0, 1.0)
                        } else {
                            (slot.warmup_frames as f32 / 12.0).clamp(0.0, 1.0)
                        };
                        let form_anom =
                            ((patch_distortions[idx] / med_form_dist) - 1.0).clamp(-0.5, 3.0);
                        let see_rms = slot.seeing_rms_px.clamp(0.0, 2.0);
                        let mesh_off = slot.mesh_offset_px.clamp(0.0, 3.0);
                        let peak3 = patch_peak_3x3[idx].clamp(0.0, 6.0);
                        feats.extend_from_slice(&[
                            dx, dy, log_sx, log_sy, nx, ny, r_edge, psf_mat, form_anom, see_rms,
                            mesh_off, peak3,
                        ]);
                    } else {
                        feats.extend_from_slice(&[dx, dy, log_sx, log_sy, nx, ny, r_edge]);
                    }
                }

                let t_hive = Instant::now();
                let out = self.hive.infer(nv, feats)?;
                self.last_stage2_ms = t_hive.elapsed().as_secs_f32() * 1000.0;
                infer_ms += self.last_stage2_ms;

                let low_w_thresh = 0.25 / (nv as f32);
                let mut used = 0usize;
                let mut var_x = 0.0_f64;
                let mut var_y = 0.0_f64;

                for (&idx, &w) in valid_indices.iter().zip(out.weights.iter()) {
                    let slot = &mut self.slots[idx];
                    slot.hive_weight = w.clamp(0.0, 1.0);
                    let wf = w as f64;
                    var_x += (wf * eff_sx[idx] as f64).powi(2);
                    var_y += (wf * eff_sy[idx] as f64).powi(2);

                    if nv >= 2 && w < low_w_thresh {
                        slot.gated_out = true;
                    } else {
                        used += 1;
                        if (slot.pred_x - slot.roi_x).abs() > 2.5
                            || (slot.pred_y - slot.roi_y).abs() > 2.5
                        {
                            slot.roi_x = slot.pred_x.round();
                            slot.roi_y = slot.pred_y.round();
                            if !is_stateful {
                                slot.history.clear();
                            }
                            slot.avg_patch.clear();
                        }
                    }
                }

                // Σ(w·σ)² gilt nur für unabhängige Sternfehler. Benachbarte Sterne teilen sich aber
                // dieselbe Seeing-Zelle (korrelierte Fehler); genau das hat Hive mit seiner eigenen
                // NLL-trainierten Unsicherheit gelernt. Das Maximum aus beiden ist konservativ:
                // Hive darf die Unsicherheit anheben, aber nie unter die Unabhängigkeits-Schranke drücken.
                let combine = |indep: f64, hive: f32| -> f64 {
                    if hive.is_finite() {
                        indep.max(hive as f64)
                    } else {
                        indep
                    }
                };
                (
                    out.dx_px as f64,
                    out.dy_px as f64,
                    combine(var_x.sqrt(), out.sigma_x_px).max(0.01),
                    combine(var_y.sqrt(), out.sigma_y_px).max(0.01),
                    used.max(1),
                )
            } else {
                // Klassischer Pass 1: 1/σ²-gewichteter Konsens mit Pro-Stern-Seeing-Sigma
                let mut sum_wx = 0.0_f64;
                let mut sum_wy = 0.0_f64;
                let mut sum_dx = 0.0_f64;
                let mut sum_dy = 0.0_f64;

                for &idx in &valid_indices {
                    let slot = &self.slots[idx];
                    let dx = (slot.pred_x - slot.anchor_x) as f64;
                    let dy = (slot.pred_y - slot.anchor_y) as f64;
                    let wx = 1.0 / (eff_sx[idx] as f64).powi(2);
                    let wy = 1.0 / (eff_sy[idx] as f64).powi(2);

                    sum_wx += wx;
                    sum_wy += wy;
                    sum_dx += wx * dx;
                    sum_dy += wy * dy;
                }

                let init_dx = sum_dx / sum_wx.max(1e-9);
                let init_dy = sum_dy / sum_wy.max(1e-9);

                // Klassischer Pass 2: 3.2σ-Outlier-Gating
                let mut fin_wx = 0.0_f64;
                let mut fin_wy = 0.0_f64;
                let mut fin_dx = 0.0_f64;
                let mut fin_dy = 0.0_f64;
                let mut used = 0usize;
                let nv = valid_indices.len();

                for &idx in &valid_indices {
                    let slot = &mut self.slots[idx];
                    let dx = (slot.pred_x - slot.anchor_x) as f64;
                    let dy = (slot.pred_y - slot.anchor_y) as f64;
                    let z_x = (dx - init_dx).abs() / (eff_sx[idx] as f64).max(0.08);
                    let z_y = (dy - init_dy).abs() / (eff_sy[idx] as f64).max(0.08);

                    if nv >= 4 && (z_x > 3.2 || z_y > 3.2) {
                        slot.gated_out = true;
                        continue;
                    }

                    let wx = 1.0 / (eff_sx[idx] as f64).powi(2);
                    let wy = 1.0 / (eff_sy[idx] as f64).powi(2);
                    fin_wx += wx;
                    fin_wy += wy;
                    fin_dx += wx * dx;
                    fin_dy += wy * dy;
                    used += 1;

                    if (slot.pred_x - slot.roi_x).abs() > 2.5
                        || (slot.pred_y - slot.roi_y).abs() > 2.5
                    {
                        slot.roi_x = slot.pred_x.round();
                        slot.roi_y = slot.pred_y.round();
                        if !is_stateful {
                            slot.history.clear();
                        }
                        slot.avg_patch.clear();
                    }
                }

                if used > 0 {
                    for &idx in &valid_indices {
                        let slot = &mut self.slots[idx];
                        if !slot.gated_out {
                            let wx = (1.0 / (eff_sx[idx] as f64).powi(2)) / fin_wx.max(1e-9);
                            let wy = (1.0 / (eff_sy[idx] as f64).powi(2)) / fin_wy.max(1e-9);
                            slot.hive_weight = ((wx + wy) * 0.5) as f32;
                        }
                    }
                    (
                        fin_dx / fin_wx,
                        fin_dy / fin_wy,
                        (1.0 / fin_wx).sqrt(),
                        (1.0 / fin_wy).sqrt(),
                        used,
                    )
                } else {
                    (
                        init_dx,
                        init_dy,
                        (1.0 / sum_wx).sqrt(),
                        (1.0 / sum_wy).sqrt(),
                        0,
                    )
                }
            };

        // Argus V4.0: Aktualisiertes Pro-Stern-Gedächtnis nur für nicht-gegatete, nicht-gebannte Sterne übernehmen
        // Argus V4.1/V4.2: Subpixel-zentrierte 2D-PSF- & 2D-Seeing-Varianzkarte aktualisieren
        // + V4.2 Allwetter-Anomalie-Guard: schützt die 500-Frame-PSF-Karte vor Regentropfen, Cosmic Rays & Wolken!
        if !self.freeze_memory {
            if uses_psf_map {
                let mut centered = vec![0.0_f32; p * p];
                let margin_ok = 3.0_f32;
                let max_ok = (p as f32) - 4.0;
                for (i, slot) in self.slots.iter_mut().enumerate() {
                    if !slot.banned && (!slot.gated_out || slot.warmup_frames <= 2) {
                        let (ox, oy) = origins[i];
                        let lx = slot.pred_x - ox;
                        let ly = slot.pred_y - oy;
                        if lx.is_finite()
                            && ly.is_finite()
                            && lx >= margin_ok
                            && lx <= max_ok
                            && ly >= margin_ok
                            && ly <= max_ok
                        {
                            center_patch_bilinear(&current_norms[i], p, lx, ly, &mut centered);
                            if slot.psf_mean.len() != p * p {
                                slot.psf_mean.clear();
                                slot.psf_mean.resize(p * p, 0.0);
                                slot.psf_var.clear();
                                slot.psf_var.resize(p * p, 0.0);
                                slot.psf_frames = 0;
                            }

                            // V4.2 Wetter-/Anomalie-Guard ab Frame 8: verhindert Vergiftung der Langzeit-PSF-Karte
                            if slot.psf_frames >= 8 {
                                let form_bad = self.seeing_model_enabled
                                    && patch_distortions[i] > med_form_dist * 1.45;
                                let cur_core = center_core_peak(&centered, p);
                                let tpl_core = center_core_peak(&slot.psf_mean, p);
                                let flux_anomaly = tpl_core > 0.35
                                    && (cur_core < tpl_core * 0.45 || cur_core > tpl_core * 2.25);
                                if form_bad || flux_anomaly {
                                    continue;
                                }
                            }

                            slot.psf_frames += 1;
                            // Exaktes Mittel bis ~83 Frames, danach sanftes ~83-Frame-EMA (folgt langsamem Seeing-Wandel)
                            let alpha = (1.0 / slot.psf_frames as f32).max(0.012);
                            if slot.psf_frames == 1 {
                                slot.psf_mean.copy_from_slice(&centered);
                                slot.psf_var.fill(0.0);
                            } else {
                                for k in 0..(p * p) {
                                    let diff = centered[k] - slot.psf_mean[k];
                                    slot.psf_mean[k] += alpha * diff;
                                    slot.psf_var[k] =
                                        (1.0 - alpha) * slot.psf_var[k] + alpha * (diff * diff);
                                }
                            }
                        }
                    }
                }
            } else if let Some(ref mem_out) = mem_out_opt {
                for (i, slot) in self.slots.iter_mut().enumerate() {
                    if !slot.banned && (!slot.gated_out || slot.warmup_frames <= 2) {
                        if slot.memory.len() != mem_dim {
                            slot.memory.resize(mem_dim, 0.0);
                        }
                        for d in 0..mem_dim {
                            let v = mem_out[[i, d]];
                            slot.memory[d] = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
                        }
                        slot.memory_frames += 1;
                    }
                }
            }
        }

        self.last_fused_dx_px = final_dx as f32;
        self.last_fused_dy_px = final_dy as f32;

        Ok(Some(GuideMeasurement {
            frame_id: frame.frame_id,
            ra_arcsec: (final_dx * plate_scale) as f32,
            dec_arcsec: (final_dy * plate_scale) as f32,
            sigma_ra_arcsec: (sig_x_px * plate_scale) as f32,
            sigma_dec_arcsec: (sig_y_px * plate_scale) as f32,
            total_slots: n,
            used_slots,
            infer_ms,
            pulse_ra_ms: 0,
            pulse_dec_ms: 0,
        }))
    }
}

/// Verlustfreie D4-Symmetrie-Quellkoordinaten `(src_y, src_x)` für Zielpixel `(y, x)` auf `p×p`.
/// `k = 0..4`: 0°, 90° CW, 180°, 270° CW; `k = 4..8`: Flip-H, Flip-V, Transponiert, Anti-Transponiert.
#[inline]
fn d4_src_coords(y: usize, x: usize, p: usize, k: usize) -> (usize, usize) {
    let m = p - 1;
    match k & 7 {
        0 => (y, x),             // Identität
        1 => (m - x, y),         // 90° CW: (x, y) -> (m - y, x)
        2 => (m - y, m - x),     // 180°
        3 => (x, m - y),         // 270° CW
        4 => (y, m - x),         // Flip Horizontal
        5 => (m - y, x),         // Flip Vertikal
        6 => (x, y),             // Transponiert
        _ => (m - x, m - y),     // Anti-Transponiert
    }
}

/// Transformiert eine Vorhersage `(x, y, sigma_x, sigma_y)` aus dem k-ten D4-View exakt zurück
/// ins Original-Patch-Koordinatensystem `[0 .. p-1]`.
#[inline]
fn d4_invert_pred(pred: StarPrediction, p: usize, k: usize) -> StarPrediction {
    let m = (p - 1) as f32;
    let (x, y, sx, sy) = match k & 7 {
        0 => (pred.x, pred.y, pred.sigma_x, pred.sigma_y),
        1 => (pred.y, m - pred.x, pred.sigma_y, pred.sigma_x),
        2 => (m - pred.x, m - pred.y, pred.sigma_x, pred.sigma_y),
        3 => (m - pred.y, pred.x, pred.sigma_y, pred.sigma_x),
        4 => (m - pred.x, pred.y, pred.sigma_x, pred.sigma_y),
        5 => (pred.x, m - pred.y, pred.sigma_x, pred.sigma_y),
        6 => (pred.y, pred.x, pred.sigma_y, pred.sigma_x),
        _ => (m - pred.y, m - pred.x, pred.sigma_y, pred.sigma_x),
    };
    StarPrediction {
        x,
        y,
        sigma_x: sx,
        sigma_y: sy,
    }
}

/// Verschiebt einen gespeicherten Historien-Patch um `(+shift_x, +shift_y)` (neues ROI-Origin minus altes).
fn shift_patch_integer(src: &[f32], p: usize, shift_x: isize, shift_y: isize, dst: &mut [f32]) {
    let pi = p as isize;
    for y in 0..p {
        let sy = y as isize + shift_y;
        let row = y * p;
        if sy < 0 || sy >= pi {
            for x in 0..p {
                dst[row + x] = 0.0;
            }
            continue;
        }
        let srow = (sy as usize) * p;
        for x in 0..p {
            let sx = x as isize + shift_x;
            if sx < 0 || sx >= pi {
                dst[row + x] = 0.0;
            } else {
                dst[row + x] = src[srow + sx as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d4_symmetry_roundtrip_exact() {
        let p = 16usize;
        let true_x = 3.3_f32;
        let true_y = 1.7_f32;
        let mut src = vec![0.0_f32; p * p];
        // Asymmetrischer Subpixel-Gauss-Stern bei (3.3, 1.7)
        for y in 0..p {
            for x in 0..p {
                let dx = x as f32 - true_x;
                let dy = y as f32 - true_y;
                src[y * p + x] = (-0.5 * (dx * dx / 1.44 + dy * dy / 2.25)).exp();
            }
        }

        for k in 0..8 {
            let mut sum = 0.0_f32;
            let mut cx = 0.0_f32;
            let mut cy = 0.0_f32;
            for y in 0..p {
                for x in 0..p {
                    let (sy, sx) = d4_src_coords(y, x, p, k);
                    let v = src[sy * p + sx];
                    sum += v;
                    cx += x as f32 * v;
                    cy += y as f32 * v;
                }
            }
            let pred_k = StarPrediction {
                x: cx / sum,
                y: cy / sum,
                sigma_x: if matches!(k, 1 | 3 | 6 | 7) { 0.08 } else { 0.04 },
                sigma_y: if matches!(k, 1 | 3 | 6 | 7) { 0.04 } else { 0.08 },
            };
            let inv = d4_invert_pred(pred_k, p, k);
            // Referenz-Schwerpunkt im Original (k = 0)
            let ref_p = d4_invert_pred(
                StarPrediction {
                    x: {
                        let mut s = 0.0;
                        let mut c = 0.0;
                        for y in 0..p {
                            for x in 0..p {
                                s += src[y * p + x];
                                c += x as f32 * src[y * p + x];
                            }
                        }
                        c / s
                    },
                    y: {
                        let mut s = 0.0;
                        let mut c = 0.0;
                        for y in 0..p {
                            for x in 0..p {
                                s += src[y * p + x];
                                c += y as f32 * src[y * p + x];
                            }
                        }
                        c / s
                    },
                    sigma_x: 0.04,
                    sigma_y: 0.08,
                },
                p,
                0,
            );
            assert!(
                (inv.x - ref_p.x).abs() < 1e-5 && (inv.y - ref_p.y).abs() < 1e-5,
                "D4 k={k} mismatch: inv=({}, {}) vs ref=({}, {})",
                inv.x,
                inv.y,
                ref_p.x,
                ref_p.y
            );
            assert!((inv.sigma_x - 0.04).abs() < 1e-6);
            assert!((inv.sigma_y - 0.08).abs() < 1e-6);
        }
    }

    /// Bild mit hellen Gauss-Sternen auf einem Raster, damit der Detektor genug Kandidaten findet.
    fn star_grid_frame(w: usize, h: usize) -> CameraFrame {
        let mut pixels = vec![1000u16; w * h];
        for (i, v) in pixels.iter_mut().enumerate() {
            *v += ((i * 7919) % 23) as u16; // leichtes Rauschen
        }
        for cy in (60..h - 60).step_by(40) {
            for cx in (60..w - 60).step_by(40) {
                for y in cy - 4..=cy + 4 {
                    for x in cx - 4..=cx + 4 {
                        let d2 = ((x as f32 - cx as f32).powi(2) + (y as f32 - cy as f32).powi(2)) / 2.0;
                        let v = pixels[y * w + x] as f32 + 20000.0 * (-d2).exp();
                        pixels[y * w + x] = v.min(65535.0) as u16;
                    }
                }
            }
        }
        CameraFrame {
            frame_id: 1,
            width: w,
            height: h,
            max_adu: 65535,
            pixels,
            exposure_s: 1.0,
            readout_ms: 0.0,
            captured_at: Instant::now(),
        }
    }

    #[test]
    fn banned_slots_are_replaced_not_accumulated() {
        let frame = star_grid_frame(640, 480);
        let mut orch = StarOrchestrator::new();
        let start = detect_stars_with_margin(&frame, 8, 40);
        assert!(start.len() >= 8, "Testbild liefert zu wenige Sterne: {}", start.len());
        orch.lock_stars(&start[..8], 8, 16);
        let target = orch.slots.len();

        // Wiederholt den ersten Slot bannen (wie die Mesh-Anomalie bei Rauschen oder Satelliten)
        for _ in 0..50 {
            if let Some(s) = orch.slots.first_mut() {
                s.banned = true;
            }
            orch.maintain_border_collar(&frame, 16);
            assert!(
                orch.slots.len() <= target,
                "Schwarm wächst über die Sollgröße: {} > {target}",
                orch.slots.len()
            );
            assert!(orch.slots.iter().all(|s| !s.banned));
        }
    }
}