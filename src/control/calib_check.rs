//! Plausibilitätsprüfung einer Kreuz-Kalibrierung (wie PHD2s "Calibration Sanity Check"):
//! zu kurze Strecke, nicht rechtwinklige Achsen, RA/DEC-Raten passen nicht zur Deklination,
//! deutliche Abweichung von der letzten Kalibrierung. Die Prüfung warnt nur, sie verwirft nichts.

/// Mindeststrecke pro Achse (Pixel). Argus mittelt über viele Sterne, daher reicht weniger als
/// bei PHD2 (25 px mit einem Stern): bei 4 px liegt der Winkelfehler unter 1°.
pub const MIN_DIST_PX: f64 = 4.0;
/// Größte Abweichung der Achsen von 90° (wie PHD2).
pub const ORTHO_TOL_DEG: f64 = 12.5;
/// Größte relative Abweichung der RA-Rate von DEC-Rate · cos(Dec).
pub const RATE_RATIO_TOL: f64 = 0.20;
/// Deklination, bis zu der der Ratenvergleich aussagekräftig ist (darüber wird cos(Dec) klein).
pub const RATE_CHECK_MAX_DEC: f64 = 60.0;
/// Größte Winkeländerung gegenüber der letzten Kalibrierung.
pub const ANGLE_CHANGE_DEG: f64 = 5.0;
/// Größte relative Ratenänderung gegenüber der letzten Kalibrierung.
pub const RATE_CHANGE_TOL: f64 = 0.20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalAxis {
    Ra,
    Dec,
}

/// Ergebnis einer Kalibrierung, wie es die Prüfung braucht.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalibSummary {
    /// Richtung der Sternbewegung bei Ost- bzw. Nord-Pulsen (Sensor, Einheitsvektoren)
    pub east_unit: (f64, f64),
    pub north_unit: (f64, f64),
    /// Gemessene Raten ("/s Sternbewegung); RA enthält cos(Dec) der Kalibrierung
    pub ra_rate_as_s: f64,
    pub dec_rate_as_s: f64,
    /// Zurückgelegte Strecke pro Achse (Pixel)
    pub ra_dist_px: f64,
    pub dec_dist_px: f64,
    /// Deklination der Kalibrierung, `None` ohne Montierungsdaten
    pub dec_deg: Option<f64>,
    pub pier_side: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CalIssue {
    ShortDistance { axis: CalAxis, px: f64 },
    NotOrthogonal { error_deg: f64 },
    RateRatio { expected_ra_as_s: f64, measured_ra_as_s: f64 },
    AngleChanged { deg: f64 },
    RateChanged { axis: CalAxis, pct: f64 },
}

fn angle_of(v: (f64, f64)) -> f64 {
    v.1.atan2(v.0).to_degrees()
}

/// Kleinster Winkel zwischen zwei Richtungen (0 .. 180°).
fn angle_diff(a: (f64, f64), b: (f64, f64)) -> f64 {
    let d = (angle_of(a) - angle_of(b)).rem_euclid(360.0);
    if d > 180.0 { 360.0 - d } else { d }
}

fn finite_dir(v: (f64, f64)) -> bool {
    v.0.is_finite() && v.1.is_finite() && v.0.hypot(v.1) > 1e-6
}

pub fn check(cur: &CalibSummary, prev: Option<&CalibSummary>) -> Vec<CalIssue> {
    let mut issues = Vec::new();
    if !finite_dir(cur.east_unit) || !finite_dir(cur.north_unit) {
        return issues;
    }

    for (axis, px) in [(CalAxis::Ra, cur.ra_dist_px), (CalAxis::Dec, cur.dec_dist_px)] {
        if px.is_finite() && px < MIN_DIST_PX {
            issues.push(CalIssue::ShortDistance { axis, px });
        }
    }

    // Spiegelung (OAG) dreht den Umlaufsinn, daher nur der Betrag der Abweichung von 90°
    let ortho_err = (angle_diff(cur.east_unit, cur.north_unit) - 90.0).abs();
    if ortho_err > ORTHO_TOL_DEG {
        issues.push(CalIssue::NotOrthogonal { error_deg: ortho_err });
    }

    if let Some(dec) = cur.dec_deg
        && dec.abs() <= RATE_CHECK_MAX_DEC
        && cur.ra_rate_as_s > 0.0
        && cur.dec_rate_as_s > 0.0
    {
        let expected = cur.dec_rate_as_s * dec.to_radians().cos();
        if (cur.ra_rate_as_s / expected - 1.0).abs() > RATE_RATIO_TOL {
            issues.push(CalIssue::RateRatio {
                expected_ra_as_s: expected,
                measured_ra_as_s: cur.ra_rate_as_s,
            });
        }
    }

    if let Some(p) = prev
        && finite_dir(p.east_unit)
    {
        // Nach einem Meridian-Flip zeigt die RA-Richtung entgegengesetzt: dann modulo 180°
        let mut d = angle_diff(cur.east_unit, p.east_unit);
        if cur.pier_side != p.pier_side && cur.pier_side >= 0 && p.pier_side >= 0 {
            d = d.min(180.0 - d);
        }
        if d > ANGLE_CHANGE_DEG {
            issues.push(CalIssue::AngleChanged { deg: d });
        }
        // RA-Rate auf den Äquator bezogen vergleichen, nur wenn cos(Dec) bei beiden aussagekräftig
        if let (Some(dc), Some(dp)) = (cur.dec_deg, p.dec_deg)
            && dc.abs() <= RATE_CHECK_MAX_DEC
            && dp.abs() <= RATE_CHECK_MAX_DEC
            && cur.ra_rate_as_s > 0.0
            && p.ra_rate_as_s > 0.0
        {
            let rc = cur.ra_rate_as_s / dc.to_radians().cos();
            let rp = p.ra_rate_as_s / dp.to_radians().cos();
            let pct = (rc / rp - 1.0) * 100.0;
            if pct.abs() > RATE_CHANGE_TOL * 100.0 {
                issues.push(CalIssue::RateChanged { axis: CalAxis::Ra, pct });
            }
        }
        if cur.dec_rate_as_s > 0.0 && p.dec_rate_as_s > 0.0 {
            let pct = (cur.dec_rate_as_s / p.dec_rate_as_s - 1.0) * 100.0;
            if pct.abs() > RATE_CHANGE_TOL * 100.0 {
                issues.push(CalIssue::RateChanged { axis: CalAxis::Dec, pct });
            }
        }
    }
    issues
}

/// Pulslänge (ms), mit der `steps` Pulse den Stern um `target_px` Pixel bewegen (wie PHD2s
/// Rechner für die Kalibrier-Schrittweite). Maßgeblich ist die langsamere RA-Achse bei `dec_deg`
/// (cos(Dec) höchstens bis 60° berücksichtigt, darüber würden die Pulse unnötig lang).
pub fn pulse_for_distance(
    target_px: f64,
    steps: usize,
    plate_scale_as_px: f64,
    guide_rate_as_s: f64,
    dec_deg: f64,
    min_ms: u32,
    max_ms: u32,
) -> u32 {
    let cos_dec = dec_deg.to_radians().cos().abs().max(0.5);
    let rate = (guide_rate_as_s * cos_dec).max(0.1);
    let total_s = target_px * plate_scale_as_px / rate;
    let ms = total_s / steps.max(1) as f64 * 1000.0;
    if ms.is_finite() {
        (ms.round() as u32).clamp(min_ms, max_ms)
    } else {
        min_ms
    }
}

/// Abweichung vom rechten Winkel, bis zu der die Kalibrierung als gut gilt.
pub const ORTHO_GOOD_DEG: f64 = 5.0;
/// Strecke pro Achse (Pixel), ab der die Kalibrierung als gut gilt.
pub const DIST_GOOD_PX: f64 = 8.0;

/// Gesamturteil über eine Kalibrierung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CalGrade {
    Good,
    Fair,
    Poor,
}

/// Was das Urteil unter "gut" drückt, ohne ein Befund der Prüfung zu sein.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CalRemark {
    /// Achsen etwas schief, aber unter der Warnschwelle
    SlightlySkewed { error_deg: f64 },
    /// Strecke reicht, ist aber knapp
    ShortishDistance { axis: CalAxis, px: f64 },
    /// DEC-Getriebespiel ließ sich nicht freiräumen
    DecBacklashNotCleared,
    /// Hohe Deklination: RA-Strecke und Ratenvergleich sind weniger aussagekräftig
    HighDeclination { dec_deg: f64 },
}

/// Bewertung einer Kalibrierung mit den Kennzahlen, die die Oberfläche zeigt.
#[derive(Debug, Clone, PartialEq)]
pub struct CalQuality {
    pub grade: CalGrade,
    /// Abweichung der Achsen vom rechten Winkel (Grad)
    pub ortho_err_deg: f64,
    pub ra_dist_px: f64,
    pub dec_dist_px: f64,
    pub remarks: Vec<CalRemark>,
}

/// Bewertet eine Kalibrierung: schlecht bei Befunden, die das Guiding direkt verschlechtern
/// (zu kurze Strecke, schiefe Achsen, unplausible Raten), brauchbar bei Änderungen gegenüber
/// der letzten Kalibrierung oder knappen Werten, sonst gut.
pub fn assess(cur: &CalibSummary, issues: &[CalIssue], dec_backlash_cleared: bool) -> CalQuality {
    let ortho_err_deg = if finite_dir(cur.east_unit) && finite_dir(cur.north_unit) {
        (angle_diff(cur.east_unit, cur.north_unit) - 90.0).abs()
    } else {
        f64::NAN
    };
    let mut remarks = Vec::new();
    if ortho_err_deg.is_finite() && ortho_err_deg > ORTHO_GOOD_DEG && ortho_err_deg <= ORTHO_TOL_DEG {
        remarks.push(CalRemark::SlightlySkewed { error_deg: ortho_err_deg });
    }
    for (axis, px) in [(CalAxis::Ra, cur.ra_dist_px), (CalAxis::Dec, cur.dec_dist_px)] {
        if px.is_finite() && (MIN_DIST_PX..DIST_GOOD_PX).contains(&px) {
            remarks.push(CalRemark::ShortishDistance { axis, px });
        }
    }
    if !dec_backlash_cleared {
        remarks.push(CalRemark::DecBacklashNotCleared);
    }
    if let Some(dec) = cur.dec_deg
        && dec.abs() > RATE_CHECK_MAX_DEC
    {
        remarks.push(CalRemark::HighDeclination { dec_deg: dec });
    }

    let poor = !ortho_err_deg.is_finite()
        || issues.iter().any(|i| {
            matches!(
                i,
                CalIssue::ShortDistance { .. } | CalIssue::NotOrthogonal { .. } | CalIssue::RateRatio { .. }
            )
        });
    let grade = if poor {
        CalGrade::Poor
    } else if !issues.is_empty() || !remarks.is_empty() {
        CalGrade::Fair
    } else {
        CalGrade::Good
    };
    CalQuality {
        grade,
        ortho_err_deg,
        ra_dist_px: cur.ra_dist_px,
        dec_dist_px: cur.dec_dist_px,
        remarks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(deg: f64) -> (f64, f64) {
        let r = deg.to_radians();
        (r.cos(), r.sin())
    }

    fn good(angle: f64, dec: f64) -> CalibSummary {
        CalibSummary {
            east_unit: unit(angle),
            north_unit: unit(angle + 90.0),
            ra_rate_as_s: 7.5 * dec.to_radians().cos(),
            dec_rate_as_s: 7.5,
            ra_dist_px: 12.0,
            dec_dist_px: 12.0,
            dec_deg: Some(dec),
            pier_side: 0,
        }
    }

    #[test]
    fn clean_calibration_passes() {
        assert!(check(&good(30.0, 20.0), None).is_empty());
        // gespiegelt (OAG): Nord liegt -90° statt +90°
        let mut m = good(30.0, 20.0);
        m.north_unit = unit(30.0 - 90.0);
        assert!(check(&m, None).is_empty());
    }

    #[test]
    fn short_distance_and_skew_are_reported() {
        let mut c = good(10.0, 0.0);
        c.dec_dist_px = 2.0;
        c.north_unit = unit(10.0 + 70.0);
        let issues = check(&c, None);
        assert!(issues.contains(&CalIssue::ShortDistance { axis: CalAxis::Dec, px: 2.0 }));
        assert!(issues.iter().any(|i| matches!(i, CalIssue::NotOrthogonal { error_deg } if (*error_deg - 20.0).abs() < 1e-6)));
    }

    #[test]
    fn rate_ratio_flags_backlash_shortened_dec_leg() {
        let mut c = good(0.0, 30.0);
        c.dec_rate_as_s = 4.0; // Nord-Abschnitt durch Spiel verkürzt
        assert!(check(&c, None).iter().any(|i| matches!(i, CalIssue::RateRatio { .. })));
        // hohe Deklination: kein Vergleich
        let mut h = good(0.0, 75.0);
        h.dec_rate_as_s = 4.0;
        assert!(check(&h, None).is_empty());
    }

    #[test]
    fn change_against_previous_calibration() {
        let prev = good(30.0, 10.0);
        // gleiche Ausrüstung, andere Deklination: RA-Rate skaliert mit cos(Dec), kein Befund
        assert!(check(&good(32.0, 45.0), Some(&prev)).is_empty());
        // Kamera gedreht
        assert!(check(&good(45.0, 10.0), Some(&prev)).iter().any(|i| matches!(i, CalIssue::AngleChanged { .. })));
        // nach Meridian-Flip: Ost zeigt entgegengesetzt, das ist keine Änderung
        let mut flipped = good(210.0, 10.0);
        flipped.pier_side = 1;
        assert!(check(&flipped, Some(&prev)).is_empty());
        // halbe Guide-Rate in beiden Achsen
        let mut slow = good(30.0, 10.0);
        slow.ra_rate_as_s *= 0.5;
        slow.dec_rate_as_s *= 0.5;
        let issues = check(&slow, Some(&prev));
        assert!(issues.iter().any(|i| matches!(i, CalIssue::RateChanged { axis: CalAxis::Ra, .. })));
        assert!(issues.iter().any(|i| matches!(i, CalIssue::RateChanged { axis: CalAxis::Dec, .. })));
    }

    #[test]
    fn pulse_length_for_target_distance() {
        // 1.94 "/px, 7.5 "/s, Äquator: 4 Pulse über 12 px = 23.3" -> 3.1 s -> 776 ms
        assert_eq!(pulse_for_distance(12.0, 4, 1.94, 7.5, 0.0, 100, 3000), 776);
        // Dec 60°: RA halb so schnell -> doppelte Pulslänge
        assert_eq!(pulse_for_distance(12.0, 4, 1.94, 7.5, 60.0, 100, 3000), 1552);
        // Dec 80°: auf cos 60° begrenzt
        assert_eq!(pulse_for_distance(12.0, 4, 1.94, 7.5, 80.0, 100, 3000), 1552);
        assert_eq!(pulse_for_distance(100.0, 4, 5.0, 1.0, 0.0, 100, 3000), 3000);
    }
    #[test]
    fn quality_grades() {
        let c = good(30.0, 20.0);
        let q = assess(&c, &check(&c, None), true);
        assert_eq!(q.grade, CalGrade::Good);
        assert!(q.ortho_err_deg < 1e-6);
        // leicht schief und knappe Strecke: brauchbar
        let mut f = good(30.0, 20.0);
        f.north_unit = unit(30.0 + 97.0);
        f.dec_dist_px = 6.0;
        let q = assess(&f, &check(&f, None), true);
        assert_eq!(q.grade, CalGrade::Fair);
        assert_eq!(q.remarks.len(), 2);
        // Spiel nicht freigeräumt: brauchbar
        assert_eq!(assess(&c, &[], false).grade, CalGrade::Fair);
        // zu kurze Strecke: schlecht
        let mut p = good(30.0, 20.0);
        p.ra_dist_px = 2.0;
        assert_eq!(assess(&p, &check(&p, None), true).grade, CalGrade::Poor);
    }
}
