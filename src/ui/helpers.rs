//! Kleine Hilfsfunktionen des Haupt-UIs: Session-Log, FITS-Diagnose, Auto-Exposure, Pulse-Formatierung.

use crate::hardware::CameraFrame;
use crate::hardware::telescope::MountState;
use crate::ui::i18n::t;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn format_clock_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let s = secs % 60;
    let m = (secs / 60) % 60;
    let h = (secs / 3600) % 24;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Schreibt eine zeitgestempelte Zeile in `logs/argus_session.log` (für Beta-Fehleranalyse & Watchdogs).
pub(super) fn append_session_log(level: &str, msg: &str) {
    use std::io::Write;
    let _ = std::fs::create_dir_all("logs");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("logs/argus_session.log")
    {
        let ts = format_clock_hms();
        let _ = writeln!(f, "[{ts}] [{level}] {msg}");
    }
}

/// Schreibt einen standardkonformen 16-Bit-FITS-Diagnose-Frame (`BITPIX=16`, `BZERO=32768`, 2880-Byte-Blöcke).
pub(super) fn write_u16_fits(path: &std::path::Path, frame: &CameraFrame) -> std::io::Result<()> {
    let mut header = Vec::<u8>::with_capacity(2880);
    let mut push_card = |card: String| {
        let mut bytes = card.into_bytes();
        bytes.truncate(80);
        bytes.resize(80, b' ');
        header.extend_from_slice(&bytes);
    };
    push_card(format!("{:<8}= {:>20}", "SIMPLE", "T"));
    push_card(format!("{:<8}= {:>20}", "BITPIX", 16));
    push_card(format!("{:<8}= {:>20}", "NAXIS", 2));
    push_card(format!("{:<8}= {:>20}", "NAXIS1", frame.width));
    push_card(format!("{:<8}= {:>20}", "NAXIS2", frame.height));
    push_card(format!("{:<8}= {:>20}", "BZERO", 32768));
    push_card(format!("{:<8}= {:>20}", "BSCALE", 1));
    push_card(format!("{:<8}= {:>20.4}", "EXPTIME", frame.exposure_s));
    push_card(format!("{:<8}= {:>20}", "FRAMEID", frame.frame_id));
    push_card(format!("{:<8}= '{:<18}'", "CREATOR", "ARGUS-DIAG"));
    push_card("END".to_string());
    let pad_h = (2880 - (header.len() % 2880)) % 2880;
    header.resize(header.len() + pad_h, b' ');

    let data_bytes_len = frame.pixels.len() * 2;
    let pad_d = (2880 - (data_bytes_len % 2880)) % 2880;
    let mut out = Vec::with_capacity(header.len() + data_bytes_len + pad_d);
    out.extend_from_slice(&header);
    for &px in &frame.pixels {
        let signed = px.wrapping_sub(32768) as i16;
        out.extend_from_slice(&signed.to_be_bytes());
    }
    out.resize(out.len() + pad_d, 0u8);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, out)
}

/// Berechnet die nächste optimale Belichtungszeit für Fast-Track Auto-Exposure (mit Dark-Library-Snap).
pub(super) fn select_auto_exposure_step(
    current_s: f64,
    min_s: f64,
    max_s: f64,
    target_snr: f32,
    med_stars: usize,
    med_snr: f32,
    dark_exposures_s: &[f64],
) -> Option<(f64, bool)> {
    let lo = min_s.clamp(0.05, 5.0);
    let hi = max_s.clamp(lo, 5.0);

    // 1) Stufenliste bauen: bevorzugt exakte Dark-Library-Stufen in [lo, hi] (Dark-Snap!)
    let mut dark_tiers: Vec<f64> = dark_exposures_s
        .iter()
        .copied()
        .filter(|&e| e >= lo - 0.01 && e <= hi + 0.01)
        .collect();
    dark_tiers.sort_by(|a, b| a.total_cmp(b));
    dark_tiers.dedup_by(|a, b| (*a - *b).abs() < 0.02);

    let (tiers, snapped_dark) = if dark_tiers.len() >= 2 {
        (dark_tiers, true)
    } else {
        const STD_STEPS: &[f64] = &[0.2, 0.3, 0.5, 0.8, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0];
        let mut std_t: Vec<f64> = STD_STEPS
            .iter()
            .copied()
            .filter(|&e| e >= lo - 1e-3 && e <= hi + 1e-3)
            .collect();
        if std_t.is_empty() {
            std_t.push(lo);
            if (hi - lo).abs() > 0.02 {
                std_t.push(hi);
            }
        }
        (std_t, false)
    };

    // Aktuellen nächstgelegenen Index bestimmen
    let mut cur_idx = 0usize;
    let mut best_diff = f64::MAX;
    for (i, &t) in tiers.iter().enumerate() {
        let d = (t - current_s).abs();
        if d < best_diff {
            best_diff = d;
            cur_idx = i;
        }
    }

    // Hysterese gegen Pendeln:
    // - Zu schwach / zu wenige Sterne -> 1 Stufe hoch
    // - Reichlich helle Sterne -> 1 Stufe runter (schnellere Guiding-Kadenz!)
    let next_idx = if med_stars < 4 || med_snr < target_snr * 0.72 {
        (cur_idx + 1).min(tiers.len() - 1)
    } else if med_stars >= 8 && med_snr > target_snr * 1.65 {
        cur_idx.saturating_sub(1)
    } else {
        cur_idx
    };

    let next_s = tiers[next_idx];
    if (next_s - current_s).abs() >= 0.03 {
        Some((next_s, snapped_dark))
    } else {
        None
    }
}

pub(super) fn format_pulse_dir(dir: Option<u8>, ms: u32) -> String {
    match (dir, ms) {
        (Some(0), m) if m > 0 => format!("{} {m} ms", t("North", "Nord")),
        (Some(1), m) if m > 0 => format!("{} {m} ms", t("South", "Süd")),
        (Some(2), m) if m > 0 => format!("{} {m} ms", t("East", "Ost")),
        (Some(3), m) if m > 0 => format!("West {m} ms"),
        _ => "—".into(),
    }
}

/// DEC-Guide-Rate (\"/s) aus einer Kalibrierung. Die gemessene RA-Rate enthält cos(Dec) und ist
/// deshalb nie größer als die DEC-Rate (gleiche Guide-Rate beider Achsen vorausgesetzt). Liegt die
/// DEC-Messung darunter, hat Getriebespiel im Nord-Abschnitt sie verkürzt: dann gilt die RA-Rate,
/// so werden DEC-Pulse nie länger als mit dem bisherigen Verhalten. 0 = keine Messung.
pub(super) fn dec_rate_from_calibration(measured_dec_as_s: f64, ra_rate_as_s: f64) -> f64 {
    if measured_dec_as_s.is_finite() && measured_dec_as_s > 0.0 {
        measured_dec_as_s.clamp(ra_rate_as_s.max(1.5), 30.0)
    } else {
        0.0
    }
}

/// Kennung einer verbundenen Montierung für ihr automatisches Profil: Treiberart und Gerätename,
/// z. B. "ASCOM: EQMOD ASCOM HEQ5/6". ASCOM, Alpaca und INDI melden keine Seriennummer; zwei
/// baugleiche Montierungen am selben Treiber teilen sich daher ein Profil. Adresse und Port gehen
/// bewusst nicht ein, damit eine neue IP kein neues Profil erzeugt.
pub(super) fn mount_profile_key(st: &MountState) -> Option<String> {
    let name = st.name.trim();
    if !st.connected || name.is_empty() {
        return None;
    }
    let kind = st.driver_label.split_whitespace().next().unwrap_or("").trim();
    Some(if kind.is_empty() { name.to_string() } else { format!("{kind}: {name}") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn mount_key_ignores_address_and_needs_connection() {
        let mut st = MountState {
            connected: true,
            name: " EQ6-R Pro ".into(),
            driver_label: "Alpaca #0 @ http://192.168.1.20:11111".into(),
            ..MountState::default()
        };
        assert_eq!(mount_profile_key(&st).as_deref(), Some("Alpaca: EQ6-R Pro"));
        st.driver_label = "Alpaca #0 @ http://10.0.0.5:32323".into();
        assert_eq!(mount_profile_key(&st).as_deref(), Some("Alpaca: EQ6-R Pro"));
        st.driver_label = "ASCOM COM (EQMOD.Telescope)".into();
        assert_eq!(mount_profile_key(&st).as_deref(), Some("ASCOM: EQ6-R Pro"));
        st.connected = false;
        assert_eq!(mount_profile_key(&st), None);
    }

    #[test]
    fn fits_diagnostic_writer_outputs_valid_2880_aligned_fits() {
        let frame = CameraFrame {
            width: 32,
            height: 24,
            pixels: (0..(32 * 24)).map(|i| (i * 50) as u16).collect(),
            max_adu: 65535,
            exposure_s: 0.5,
            readout_ms: 4.0,
            frame_id: 42,
            captured_at: Instant::now(),
        };
        let path = std::env::temp_dir().join("argus_test_diag.fits");
        write_u16_fits(&path, &frame).expect("FITS schreiben");
        let bytes = std::fs::read(&path).expect("FITS lesen");
        let _ = std::fs::remove_file(&path);
        assert_eq!(bytes.len() % 2880, 0, "FITS muss auf 2880-Byte-Blöcke ausgerichtet sein");
        let hdr = String::from_utf8_lossy(&bytes[..2880]);
        assert!(hdr.contains("SIMPLE  =                    T"));
        assert!(hdr.contains("BITPIX  =                   16"));
        assert!(hdr.contains("NAXIS1  =                   32"));
        assert!(hdr.contains("NAXIS2  =                   24"));
        assert!(hdr.contains("BZERO   =                32768"));
    }

    #[test]
    fn auto_exposure_snaps_to_dark_library_tiers() {
        let darks = [0.2, 0.5, 1.0, 2.0];
        // Sehr hell -> 1 Stufe kürzer (1.0s -> 0.5s, exakt auf Dark-Library!)
        let down = select_auto_exposure_step(1.0, 0.2, 2.0, 18.0, 14, 42.0, &darks);
        assert_eq!(down, Some((0.5, true)));
        // Zu schwach -> 1 Stufe länger (0.5s -> 1.0s)
        let up = select_auto_exposure_step(0.5, 0.2, 2.0, 18.0, 3, 9.0, &darks);
        assert_eq!(up, Some((1.0, true)));
        // Im grünen Bereich -> keine Änderung (Hysterese!)
        let hold = select_auto_exposure_step(1.0, 0.2, 2.0, 18.0, 10, 22.0, &darks);
        assert_eq!(hold, None);
    }

    #[test]
    fn dec_rate_never_below_ra_rate() {
        // Kalibrierung bei Dec 60°: RA misst 3.75 \"/s, DEC 7.5 \"/s
        assert!((dec_rate_from_calibration(7.5, 3.75) - 7.5).abs() < 1e-9);
        // Nord-Abschnitt durch Spiel verkürzt: nicht unter die RA-Rate
        assert!((dec_rate_from_calibration(2.0, 3.75) - 3.75).abs() < 1e-9);
        // keine Messung: 0 = wie RA
        assert_eq!(dec_rate_from_calibration(0.0, 3.75), 0.0);
        assert_eq!(dec_rate_from_calibration(f64::NAN, 3.75), 0.0);
    }
}

/// Auswahl aus festen Optionen als Dropdown. Liefert `true`, wenn sich der Wert geändert hat.
pub(in crate::ui) fn choice_combo<T: PartialEq + Copy>(
    ui: &mut eframe::egui::Ui,
    id: &str,
    value: &mut T,
    options: &[T],
    label: impl Fn(T) -> String,
) -> bool {
    let before = *value;
    eframe::egui::ComboBox::from_id_salt(id)
        .selected_text(label(*value))
        .show_ui(ui, |ui| {
            for &opt in options {
                ui.selectable_value(value, opt, label(opt));
            }
        });
    *value != before
}
