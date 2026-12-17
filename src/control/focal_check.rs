//! Plausibilitätsprüfung der eingetragenen Brennweite aus der Montierungs-Kalibrierung.
//!
//! Während der Kalibrierung fährt die Montierung mit bekannter Guide-Rate (vom Treiber gemeldet,
//! Bogensekunden pro Sekunde). Die Sterne wandern dabei eine messbare Strecke in Pixeln. Daraus
//! folgt der echte Abbildungsmaßstab und mit der Pixelgröße die echte Brennweite:
//!
//! ```text
//! Maßstab ("/px) = Rate am Himmel ("/s) / Sterngeschwindigkeit (px/s)
//! Brennweite (mm) = 206.265 · Pixelgröße (µm, inkl. Binning) / Maßstab
//! ```
//!
//! Beide Achsen haben eigene Fehlerquellen. RA: Ost- und Westfahrt werden gegeneinander
//! verrechnet, eine gleichmäßige Drift fällt heraus; ein schneller periodischer Fehler (Ritzel,
//! Periode ähnlich lang wie die Kalibrierfahrt) mittelt sich aber nicht heraus und verfälscht die
//! Messung um einige Prozent (Simulator, ±0,65" bei 12 s: -10 % bis +8 %). Am Himmel bewegt
//! sich RA außerdem nur mit `Rate · cos(Dec)`, nahe am Pol wird das ungenau. DEC hat keinen
//! periodischen Fehler, kann aber durch Getriebespiel am Anfang der Nordfahrt zu kurz messen.
//! Sind beide Achsen brauchbar, warnt Argus daher nur, wenn beide in dieselbe Richtung deutlich
//! abweichen, und schlägt ihren Mittelwert vor. Ein Tippfehler oder ein vergessener Reducer
//! zeigt sich auf beiden Achsen.

/// Ab dieser relativen Abweichung warnt Argus, wenn beide Achsen sie übereinstimmend zeigen (5 %).
/// Ein Tippfehler oder ein vergessener Reducer liegt meist deutlich darüber.
pub const FOCAL_WARN_FRACTION: f64 = 0.05;
/// Schwelle, wenn nur eine Achse messbar ist (10 %): Eine einzelne Achse streut bei einer kurzen
/// Kalibrierung um einige Prozent.
pub const FOCAL_WARN_FRACTION_SINGLE: f64 = 0.10;
/// Über dieser Deklination (Betrag, Grad) wird RA nicht mehr verwendet (cos(Dec) < 0.5).
const RA_MAX_DEC_DEG: f64 = 60.0;
/// Unterhalb dieser Sterngeschwindigkeit ist die Messung zu ungenau.
const MIN_PX_PER_S: f64 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocalAxis {
    Ra,
    Dec,
    /// Mittelwert aus RA und DEC
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FocalCheck {
    pub configured_mm: f64,
    pub measured_mm: f64,
    pub axis: FocalAxis,
    /// Einzelwerte der Achsen (soweit messbar), für Log und Warnentscheidung
    pub ra_mm: Option<f64>,
    pub dec_mm: Option<f64>,
}

impl FocalCheck {
    /// Relative Abweichung gemessen gegenüber eingetragen (+0.083 = gemessen 8.3 % länger).
    pub fn deviation(&self) -> f64 {
        self.measured_mm / self.configured_mm - 1.0
    }

    /// Bei zwei Achsen müssen beide in dieselbe Richtung über der Schwelle liegen.
    pub fn is_significant(&self) -> bool {
        let dev = |mm: f64| mm / self.configured_mm - 1.0;
        match (self.ra_mm, self.dec_mm) {
            (Some(r), Some(d)) => {
                let (a, b) = (dev(r), dev(d));
                a.signum() == b.signum() && a.abs() > FOCAL_WARN_FRACTION && b.abs() > FOCAL_WARN_FRACTION
            }
            _ => self.deviation().abs() > FOCAL_WARN_FRACTION_SINGLE,
        }
    }
}

/// Berechnet die Brennweite aus der Kalibrierung. `ra_px_per_s` und `dec_px_per_s` sind die
/// gemessenen Sterngeschwindigkeiten während der Guide-Pulse, `rate_*_as_s` die vom
/// Montierungstreiber gemeldeten Guide-Raten (RA in Bogensekunden der RA-Koordinate).
/// `None`, wenn keine Achse brauchbar ist.
pub fn check_focal_length(
    ra_px_per_s: Option<f64>,
    dec_px_per_s: Option<f64>,
    dec_deg: f64,
    rate_ra_as_s: Option<f64>,
    rate_dec_as_s: Option<f64>,
    pixel_um: f64,
    configured_mm: f64,
) -> Option<FocalCheck> {
    if !(pixel_um > 0.0 && configured_mm > 0.0) {
        return None;
    }
    let usable = |px: Option<f64>, rate: Option<f64>| match (px, rate) {
        (Some(p), Some(r)) if p.is_finite() && r.is_finite() && p >= MIN_PX_PER_S && r > 0.0 => Some((p, r)),
        _ => None,
    };
    let measured = |sky_rate: f64, px_per_s: f64| 206.265 * pixel_um * px_per_s / sky_rate;
    let plausible = |mm: f64| (20.0..=20_000.0).contains(&mm).then_some(mm);

    let ra_mm = (dec_deg.abs() <= RA_MAX_DEC_DEG)
        .then(|| usable(ra_px_per_s, rate_ra_as_s))
        .flatten()
        .and_then(|(p, r)| plausible(measured(r * dec_deg.to_radians().cos(), p)));
    let dec_mm = usable(dec_px_per_s, rate_dec_as_s).and_then(|(p, r)| plausible(measured(r, p)));
    let (measured_mm, axis) = match (ra_mm, dec_mm) {
        (Some(r), Some(d)) => (0.5 * (r + d), FocalAxis::Both),
        (Some(r), None) => (r, FocalAxis::Ra),
        (None, Some(d)) => (d, FocalAxis::Dec),
        (None, None) => return None,
    };
    Some(FocalCheck { configured_mm, measured_mm, axis, ra_mm, dec_mm })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sterngeschwindigkeit in px/s für eine echte Brennweite (Umkehrung der Formel).
    fn px_per_s(true_fl: f64, pixel_um: f64, sky_rate: f64) -> f64 {
        sky_rate / (206.265 * pixel_um / true_fl)
    }

    #[test]
    fn detects_wrong_focal_length_like_first_night() {
        // Erste Nacht: 240 mm echt, 260 mm eingetragen, 2.9 µm Bin 2, Guide-Rate 7.5"/s, Dec 30°
        let pix = 5.8;
        let rate = 7.5;
        let dec: f64 = 30.0;
        let ra = px_per_s(240.0, pix, rate * dec.to_radians().cos());
        let de = px_per_s(240.0, pix, rate);
        let c = check_focal_length(Some(ra), Some(de), dec, Some(rate), Some(rate), pix, 260.0).unwrap();
        assert_eq!(c.axis, FocalAxis::Both);
        assert!((c.measured_mm - 240.0).abs() < 0.01, "{c:?}");
        assert!((c.deviation() + 0.0769).abs() < 0.001);
        assert!(c.is_significant());
        // Nur RA messbar: -7.7 % liegt unter der Einzelachsen-Schwelle
        let single = check_focal_length(Some(ra), None, dec, Some(rate), None, pix, 260.0).unwrap();
        assert_eq!(single.axis, FocalAxis::Ra);
        assert!(!single.is_significant());
    }

    #[test]
    fn correct_focal_length_passes() {
        let ra = px_per_s(1000.0, 3.76, 7.5);
        let c = check_focal_length(Some(ra * 1.01), None, 0.0, Some(7.5), None, 3.76, 1000.0).unwrap();
        assert!(!c.is_significant(), "{c:?}");
    }

    #[test]
    fn periodic_error_on_ra_alone_does_not_warn() {
        // Simulator: 260 mm echt und eingetragen, RA durch Ritzel-PE +7.7 % verfälscht, DEC sauber
        let (pix, rate, dec): (f64, f64, f64) = (2.9, 7.5, 38.0);
        let ra = px_per_s(280.0, pix, rate * dec.to_radians().cos());
        let de = px_per_s(260.0, pix, rate);
        let c = check_focal_length(Some(ra), Some(de), dec, Some(rate), Some(rate), pix, 260.0).unwrap();
        assert!(!c.is_significant(), "{c:?}");
        // Eingetragen 300 mm: beide Achsen zeigen deutlich zu kurz -> Warnung
        let c300 = check_focal_length(Some(ra), Some(de), dec, Some(rate), Some(rate), pix, 300.0).unwrap();
        assert!(c300.is_significant(), "{c300:?}");
    }

    #[test]
    fn near_pole_falls_back_to_dec() {
        let dec_rate = px_per_s(400.0, 3.76, 7.5);
        let c = check_focal_length(Some(0.4), Some(dec_rate), 75.0, Some(7.5), Some(7.5), 3.76, 400.0).unwrap();
        assert_eq!(c.axis, FocalAxis::Dec);
        assert!((c.measured_mm - 400.0).abs() < 0.01);
    }

    #[test]
    fn no_guide_rate_or_no_motion_gives_none() {
        assert!(check_focal_length(Some(2.0), Some(2.0), 0.0, None, None, 3.76, 400.0).is_none());
        assert!(check_focal_length(Some(0.05), Some(0.05), 0.0, Some(7.5), Some(7.5), 3.76, 400.0).is_none());
        assert!(check_focal_length(Some(2.0), None, 0.0, Some(7.5), None, 0.0, 400.0).is_none());
    }
}
