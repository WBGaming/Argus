//! Datensammel-Modus: Sitzung starten/stoppen und pro Frame Patches + Annotation auf die Platte schreiben.

use crate::cloud::dataset::{
    self, CameraSetup, DATASET_DIR, DarkNoisePoint, DatasetRecorder, FrameRecord, GuideSnapshot, MountSetup,
    MountSnapshot, OpticsSetup, PsfSnapshot, SessionInfo, StarInput, StarRecord,
};
use crate::hardware::CameraFrame;
use crate::ui::ArgusApp;
use crate::ui::helpers::append_session_log;
use crate::ui::i18n::is_de;
use std::path::Path;
use std::time::{Duration, Instant};

/// Was vor der Messung mit dem Frame passiert ist (für die Annotation).
#[derive(Debug, Clone, Copy, Default)]
pub(in crate::ui) struct FramePrep {
    pub dark_calibrated: bool,
    pub hotpixel_cleaned: bool,
    pub bayer_luma: bool,
}

impl ArgusApp {
    pub(in crate::ui) fn training_mode_active(&self) -> bool {
        self.dataset_recorder.is_some()
    }

    fn session_info(&self) -> SessionInfo {
        let cam = self.cam_info.as_ref();
        let ps = self.plate_scale();
        let ap = self.cfg.optics.aperture_mm;
        SessionInfo {
            schema_version: 0,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            session_id: String::new(),
            started_utc: String::new(),
            model_id: self.cfg.model.active_id.clone(),
            patch_side: dataset::PATCH_SIDE,
            pixel_format: "u16_le",
            pixel_stage: "calibrated_luma",
            camera: CameraSetup {
                name: cam.map(|c| c.name.clone()).unwrap_or_default(),
                driver: cam.map(|c| c.driver_label.clone()).unwrap_or_default(),
                width: cam.map(|c| c.width).unwrap_or(0),
                height: cam.map(|c| c.height).unwrap_or(0),
                pixel_size_um: self.cfg.optics.pixel_size_um,
                max_adu: cam.map(|c| c.max_adu).unwrap_or(0),
                bin: cam.map(|c| c.bin_x).unwrap_or(1),
                is_color: cam.is_some_and(|c| c.is_color),
                adc_bits: cam.and_then(|c| c.adc_bits),
                e_per_adu_sdk: cam.and_then(|c| c.e_per_adu),
                e_per_adu_note: cam.map(|c| c.e_per_adu_note.to_string()).unwrap_or_default(),
            },
            optics: OpticsSetup {
                guide_path: self.cfg.optics.telescope_type.clone(),
                optical_design: self.cfg.optics.optical_design.clone(),
                aperture_mm: (ap > 0.0).then_some(ap),
                focal_length_mm: self.cfg.optics.focal_length_mm,
                f_ratio: (ap > 0.0).then(|| self.cfg.optics.focal_length_mm / ap),
                filter: self.cfg.optics.filter_type.clone(),
                plate_scale_as_px: ps,
            },
            mount: MountSetup {
                connected: self.mount_state.connected,
                name: if self.mount_state.connected { self.mount_state.name.clone() } else { String::new() },
                driver: self.mount_state.driver_label.clone(),
                guide_rate_as_s: self.controller.params.guide_rate_arcsec_s,
                oag_rotator_mode: self.cfg.hardware.oag_rotator_mode,
            },
            psf_format: "f16_le: psf_mean[32x32] then psf_std[32x32] per record, model psf_map after this frame",
            dark_noise_table: self
                .dark_cal
                .library_entries
                .iter()
                .map(|e| DarkNoisePoint {
                    width: e.width,
                    height: e.height,
                    gain: e.gain,
                    exposure_ms: e.exposure_ms,
                    bias_adu: e.bias_adu,
                    read_noise_adu: e.read_noise_adu,
                    frames: e.frames_used,
                })
                .collect(),
        }
    }

    /// Fingerabdruck der Angaben, die pro Sitzung in `session.json` stehen und sich während
    /// der Aufnahme ändern lassen (Optik, Pixelgröße, Binning).
    fn training_setup_key(&self) -> String {
        let o = &self.cfg.optics;
        let bin = self.cam_info.as_ref().map(|c| c.bin_x).unwrap_or(1);
        format!(
            "{}|{}|{}|{:.1}|{:.1}|{:.2}|{}",
            o.telescope_type, o.optical_design, o.filter_type, o.aperture_mm, o.focal_length_mm, o.pixel_size_um, bin
        )
    }

    pub(in crate::ui) fn start_training_mode(&mut self) {
        if self.dataset_recorder.is_some() {
            return;
        }
        self.training_setup_pending = None;
        match DatasetRecorder::start(Path::new(DATASET_DIR), self.session_info()) {
            Ok(mut rec) => {
                rec.setup_key = self.training_setup_key();
                append_session_log("INFO", &format!("Datensammel-Modus gestartet: {}", rec.session_id));
                self.training_disk_base = dataset::total_disk_bytes(Path::new(DATASET_DIR));
                self.training_cap_reached = false;
                self.dataset_recorder = Some(rec);
            }
            Err(e) => {
                self.last_error = Some(if is_de() {
                    format!("Datensammel-Modus konnte nicht starten: {e:#}")
                } else {
                    format!("Training data mode could not start: {e:#}")
                });
            }
        }
    }

    /// Beendet die Aufnahme; liegen danach Daten bereit, fragt Argus nach dem Upload.
    pub(in crate::ui) fn stop_training_mode(&mut self) {
        if let Some(rec) = self.dataset_recorder.take() {
            append_session_log(
                "INFO",
                &format!("Datensammel-Modus beendet: {} Frames, {} Patches", rec.frames_total, rec.patches_total),
            );
            rec.finish();
        }
        self.refresh_training_pending();
        if self.training_pending.frames > 0 {
            self.show_training_prompt = true;
        }
    }

    /// Optik wurde während der Aufnahme geändert: Sobald die neuen Werte 3 s stabil sind
    /// (Ziehen an einem Regler), wird die Sitzung abgeschlossen und eine neue mit den neuen
    /// Angaben begonnen, damit jede `session.json` zu ihren Bildern passt. Bis dahin werden
    /// keine Bilder geschrieben. Gibt `true` zurück, wenn dieses Bild übersprungen werden soll.
    fn training_setup_changed(&mut self) -> bool {
        let key = self.training_setup_key();
        if self.dataset_recorder.as_ref().is_none_or(|r| r.setup_key == key) {
            self.training_setup_pending = None;
            return false;
        }
        match &self.training_setup_pending {
            Some((k, since)) if *k == key => {
                if since.elapsed() < Duration::from_secs(3) {
                    return true;
                }
            }
            _ => {
                self.training_setup_pending = Some((key, Instant::now()));
                return true;
            }
        }
        self.training_setup_pending = None;
        if let Some(old) = self.dataset_recorder.take() {
            append_session_log(
                "INFO",
                &format!(
                    "Datensammel-Modus: Optik geändert, Sitzung {} abgeschlossen ({} Frames), neue Sitzung beginnt",
                    old.session_id, old.frames_total
                ),
            );
            old.finish();
        }
        self.start_training_mode();
        self.dataset_recorder.is_none()
    }

    pub(in crate::ui) fn refresh_training_pending(&mut self) {
        let active = self.dataset_recorder.as_ref().map(|r| r.active_part_dir().to_path_buf());
        self.training_pending = dataset::scan_pending(Path::new(DATASET_DIR), active.as_deref());
    }

    fn guide_snapshot(&self, frame: &CameraFrame) -> GuideSnapshot {
        let state = if !self.orchestrator.active {
            "looping"
        } else if self.sidereal_relock_active {
            "relock"
        } else if self.paused {
            "paused"
        } else if self.settling.is_some() {
            "settling"
        } else if self.cloud_lost_since.is_some() {
            "cloud"
        } else {
            "guiding"
        };
        let mut g = GuideSnapshot { state, ..Default::default() };
        if let Some(m) = self.last_guide_meas.filter(|m| m.frame_id == frame.frame_id) {
            g.ra_as = Some(m.ra_arcsec);
            g.dec_as = Some(m.dec_arcsec);
            g.sigma_ra_as = Some(m.sigma_ra_arcsec);
            g.sigma_dec_as = Some(m.sigma_dec_arcsec);
            g.used_stars = Some(m.used_slots);
            g.total_stars = Some(m.total_slots);
            g.infer_ms = Some(m.infer_ms);
            g.pulse_ra_ms = Some(m.pulse_ra_ms);
            g.pulse_dec_ms = Some(m.pulse_dec_ms);
            g.ppec_ff_as = Some(self.last_ppec_ff_arcsec);
        }
        g
    }

    fn mount_snapshot(&self) -> MountSnapshot {
        let m = &self.mount_state;
        let rotator = self.current_rotator_deg();
        let has_rotator = self.cfg.hardware.rotator_driver != "none" && !self.cfg.hardware.rotator_driver.is_empty();
        if !m.connected {
            return MountSnapshot { rotator_deg: has_rotator.then_some(rotator), ..Default::default() };
        }
        let ha = (m.sidereal_time_h - m.ra_hours + 36.0).rem_euclid(24.0) - 12.0;
        MountSnapshot {
            connected: true,
            ra_hours: Some(m.ra_hours),
            dec_deg: Some(m.dec_deg),
            hour_angle_h: Some(ha),
            pier_side: Some(m.side_of_pier),
            tracking: m.tracking,
            rotator_deg: has_rotator.then_some(rotator),
        }
    }

    /// Schreibt den aktuellen Frame in den Datensammel-Modus (alle Sterne, volle Annotation).
    pub(in crate::ui) fn record_training_frame(&mut self, frame: &CameraFrame, prep: FramePrep) {
        if self.dataset_recorder.is_none() || self.mount_state.slewing || self.training_cap_reached {
            return;
        }
        if self.training_setup_changed() {
            return;
        }
        let guide = self.guide_snapshot(frame);
        // Bei Sternverlust (Wolken) liegen an den vorhergesagten Orten meist keine Sterne mehr:
        // nur jedes 10. Bild als Beispiel für "Stern verloren" aufzeichnen (erste Nacht: 82 %
        // leere Patches, als jedes Bild geschrieben wurde).
        if guide.state == "cloud" && frame.frame_id % dataset::CLOUD_RECORD_EVERY != 0 {
            return;
        }
        let max_stars = self.cfg.cloud.training_max_stars.clamp(1, 64);
        // PSF-Karte (Modelleingang) pro Slot alle `PSF_RECORD_EVERY` Frames mitschreiben
        let psf_side_ok = self.orchestrator.patch_size() == dataset::PATCH_SIDE;
        let psf_of = |s: &crate::orchestrator::fusion::TrackSlot| -> Option<PsfSnapshot> {
            let n = dataset::PATCH_SIDE * dataset::PATCH_SIDE;
            let due = self.dataset_recorder.as_ref().is_some_and(|r| r.psf_due(s.id));
            (psf_side_ok && due && s.psf_frames > 0 && s.psf_mean.len() == n && s.psf_var.len() == n).then(|| PsfSnapshot {
                frames: s.psf_frames,
                mean: s.psf_mean.clone(),
                std: s.psf_var.iter().map(|v| v.max(0.0).sqrt()).collect(),
            })
        };
        let inputs: Vec<StarInput> = if self.orchestrator.active {
            self.orchestrator
                .slots
                .iter()
                .take(max_stars)
                .map(|s| StarInput {
                    x: s.pred_x,
                    y: s.pred_y,
                    source: "model",
                    slot_id: Some(s.id),
                    anchor: Some((s.anchor_x, s.anchor_y)),
                    sigma: Some((s.sigma_x, s.sigma_y)),
                    hive_weight: Some(s.hive_weight),
                    gated_out: Some(s.gated_out),
                    banned: Some(s.banned),
                    form_anomaly: Some(s.form_anomaly),
                    seeing_rms_px: Some(s.seeing_rms_px),
                    elongation: None,
                    psf: psf_of(s),
                })
                .collect()
        } else {
            self.detected_stars
                .iter()
                .take(max_stars)
                .map(|d| StarInput {
                    x: d.x,
                    y: d.y,
                    source: "detector",
                    slot_id: None,
                    anchor: None,
                    sigma: None,
                    hive_weight: None,
                    gated_out: None,
                    banned: None,
                    form_anomaly: None,
                    seeing_rms_px: None,
                    elongation: Some(d.elongation),
                    psf: None,
                })
                .collect()
        };
        if inputs.is_empty() {
            return;
        }

        let max_adu = self.cam_info.as_ref().map(|c| c.max_adu).unwrap_or(frame.max_adu);
        let mut stars = Vec::with_capacity(inputs.len());
        let mut patches = Vec::with_capacity(inputs.len());
        let mut psfs = Vec::with_capacity(inputs.len());
        for s in inputs {
            let Some((x0, y0, patch)) = dataset::extract_patch(&frame.pixels, frame.width, frame.height, s.x, s.y) else {
                continue;
            };
            let m = dataset::patch_metrics(&patch, max_adu);
            stars.push(StarRecord {
                patch_index: 0,
                x0,
                y0,
                x: s.x,
                y: s.y,
                source: s.source,
                background: m.background,
                noise: m.noise,
                peak: m.peak,
                snr: m.snr,
                fwhm_px: m.fwhm_px,
                saturated: m.saturated,
                hot_pixel: m.hot_pixel,
                slot_id: s.slot_id,
                anchor_x: s.anchor.map(|a| a.0),
                anchor_y: s.anchor.map(|a| a.1),
                sigma_x: s.sigma.map(|v| v.0),
                sigma_y: s.sigma.map(|v| v.1),
                hive_weight: s.hive_weight,
                gated_out: s.gated_out,
                banned: s.banned,
                form_anomaly: s.form_anomaly,
                seeing_rms_px: s.seeing_rms_px,
                elongation: s.elongation,
                psf_index: None,
                psf_frames: None,
            });
            patches.push(patch);
            psfs.push(s.psf);
        }
        if stars.is_empty() {
            return;
        }

        let plate_scale = self.plate_scale();
        // Seeing nur bei ruhigem Zustand schätzen (kein Dither/Settling, keine Pause, keine Wolken)
        let stable = matches!(guide.state, "looping" | "guiding");
        let seeing = dataset::estimate_seeing(&stars, plate_scale, stable);
        let (sky_median_adu, sky_noise_adu) = dataset::sky_stats(&frame.pixels, frame.width, frame.height);
        let cam = self.cam_info.as_ref();
        let rec = FrameRecord {
            frame_index: 0,
            frame_id: frame.frame_id,
            t_unix_ms: dataset::unix_ms_now(),
            exposure_s: frame.exposure_s,
            gain: cam.and_then(|c| c.gain),
            bin: cam.map(|c| c.bin_x).unwrap_or(1),
            sensor_temp_c: cam.and_then(|c| c.sensor_temp_c),
            readout_ms: frame.readout_ms,
            width: frame.width,
            height: frame.height,
            dark_calibrated: prep.dark_calibrated,
            dark_read_noise_adu: if prep.dark_calibrated {
                self.dark_cal.profile.as_ref().map(|p| p.read_noise_adu)
            } else {
                None
            },
            hotpixel_cleaned: prep.hotpixel_cleaned,
            bayer_luma: prep.bayer_luma,
            sky_median_adu,
            sky_noise_adu,
            model_id: self.cfg.model.active_id.clone(),
            mount: self.mount_snapshot(),
            guide,
            seeing,
            stars,
        };

        let cap_bytes = (self.cfg.cloud.training_disk_cap_gb.max(0.5) * 1e9) as u64;
        let Some(recorder) = self.dataset_recorder.as_mut() else { return };
        if let Err(e) = recorder.write_frame(rec, &patches, &psfs) {
            let msg = if is_de() {
                format!("Datensammel-Modus: Schreibfehler, Aufnahme beendet ({e:#})")
            } else {
                format!("Training data mode: write error, recording stopped ({e:#})")
            };
            append_session_log("ERROR", &msg);
            self.last_error = Some(msg);
            self.stop_training_mode();
            return;
        }
        if self.training_disk_base + recorder.bytes_total > cap_bytes {
            self.training_cap_reached = true;
            append_session_log("WARN", "Datensammel-Modus: Speichergrenze erreicht, Aufnahme pausiert.");
        }
    }
}
