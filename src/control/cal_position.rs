//! Kalibrier-Position: Bewertung der aktuellen Teleskop-Position und Zielkoordinaten.
//!
//! Empfehlung wie bei PHD2: nahe dem Himmelsäquator (dort ist die RA-Bewegung pro Puls am
//! größten, cos(Dec) ≈ 1, und die Achsen lassen sich sauber trennen) und nahe dem Meridian
//! (geringe Refraktion, kein Flip während der Kalibrierung). Etwas östlich des Meridians, damit
//! die Montierung die Kalibrierung auf derselben Pier-Seite beendet.

/// Standard-Stundenwinkel der Kalibrier-Position: 15 min östlich des Meridians.
pub const DEFAULT_TARGET_HA_H: f64 = -0.25;

/// Grenzen der Ampel.
pub const GOOD_MAX_DEC_DEG: f64 = 20.0;
pub const GOOD_MAX_HA_H: f64 = 1.5;
pub const FAIR_MAX_DEC_DEG: f64 = 45.0;
pub const FAIR_MAX_HA_H: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalPosQuality {
    /// Gut zum Kalibrieren
    Good,
    /// Brauchbar, aber ungenauer
    Fair,
    /// Schlecht: weit vom Äquator oder vom Meridian
    Poor,
}

/// Stundenwinkel (h) im Bereich [-12, 12): negativ = östlich, positiv = westlich des Meridians.
pub fn hour_angle_h(lst_h: f64, ra_h: f64) -> f64 {
    (lst_h - ra_h + 36.0).rem_euclid(24.0) - 12.0
}

/// Bewertung einer Position nach Stundenwinkel und Deklination.
pub fn assess(ha_h: f64, dec_deg: f64) -> CalPosQuality {
    let (ha, dec) = (ha_h.abs(), dec_deg.abs());
    if dec <= GOOD_MAX_DEC_DEG && ha <= GOOD_MAX_HA_H {
        CalPosQuality::Good
    } else if dec <= FAIR_MAX_DEC_DEG && ha <= FAIR_MAX_HA_H {
        CalPosQuality::Fair
    } else {
        CalPosQuality::Poor
    }
}

/// Rektaszension (h) für den gewünschten Stundenwinkel bei der aktuellen Sternzeit.
pub fn target_ra_h(lst_h: f64, target_ha_h: f64) -> f64 {
    (lst_h - target_ha_h).rem_euclid(24.0)
}

/// Winkelabstand zweier Positionen (°), für "Ziel erreicht".
pub fn separation_deg(ra1_h: f64, dec1_deg: f64, ra2_h: f64, dec2_deg: f64) -> f64 {
    let (a1, d1) = ((ra1_h * 15.0).to_radians(), dec1_deg.to_radians());
    let (a2, d2) = ((ra2_h * 15.0).to_radians(), dec2_deg.to_radians());
    let c = d1.sin() * d2.sin() + d1.cos() * d2.cos() * (a1 - a2).cos();
    c.clamp(-1.0, 1.0).acos().to_degrees()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hour_angle_wraps_around_midnight() {
        assert!((hour_angle_h(1.0, 23.0) - 2.0).abs() < 1e-9);
        assert!((hour_angle_h(23.0, 1.0) + 2.0).abs() < 1e-9);
        assert!((hour_angle_h(5.0, 5.0)).abs() < 1e-9);
    }

    #[test]
    fn target_ra_gives_requested_hour_angle() {
        for lst in [0.1, 6.0, 23.9] {
            let ra = target_ra_h(lst, DEFAULT_TARGET_HA_H);
            assert!((0.0..24.0).contains(&ra));
            assert!((hour_angle_h(lst, ra) - DEFAULT_TARGET_HA_H).abs() < 1e-9);
        }
    }

    #[test]
    fn assess_traffic_light() {
        assert_eq!(assess(-0.25, 0.0), CalPosQuality::Good);
        assert_eq!(assess(1.0, -18.0), CalPosQuality::Good);
        assert_eq!(assess(2.0, 10.0), CalPosQuality::Fair);
        assert_eq!(assess(0.0, 40.0), CalPosQuality::Fair);
        assert_eq!(assess(0.0, 70.0), CalPosQuality::Poor);
        assert_eq!(assess(5.0, 0.0), CalPosQuality::Poor);
    }

    #[test]
    fn separation_basic() {
        assert!((separation_deg(0.0, 0.0, 0.0, 10.0) - 10.0).abs() < 1e-9);
        assert!((separation_deg(0.0, 0.0, 1.0, 0.0) - 15.0).abs() < 1e-9);
        assert!((separation_deg(23.9, 0.0, 0.1, 0.0) - 3.0).abs() < 1e-6);
    }
}
