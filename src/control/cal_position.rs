//! Kalibrier-Position: Bewertung der aktuellen Teleskop-Position und Zielkoordinaten.
//!
//! Empfehlung wie bei PHD2: nahe dem Himmelsäquator (dort ist die RA-Bewegung pro Puls am
//! größten, cos(Dec) ≈ 1, und die Achsen lassen sich sauber trennen) und nahe dem Meridian
//! (geringe Refraktion, kein Flip während der Kalibrierung).
//!
//! Seite des Meridians: Wie der Calibration Assistant von PHD2 bleibt das Ziel standardmäßig auf
//! der Seite, auf die das Teleskop gerade zeigt ([`pointing_side`]). So schwenkt eine deutsche
//! Montierung nicht über den Meridian (kein Flip, keine gespiegelte Kalibrierung, kein Risiko für
//! Kabel). Zeigt das Teleskop nach Westen, liegt das Ziel westlich des Meridians; dort steht kein
//! Flip mehr bevor. Zeigt es nach Osten, liegt das Ziel östlich, mit Abstand zum Meridian.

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

/// Seite des Meridians, auf die das Teleskop zeigt: -1.0 = östlich, +1.0 = westlich.
///
/// `pier_side` wie ASCOM: 0 = Ost, 1 = West, -1 = unbekannt. Pier-Seite West heißt bei einer
/// deutschen Montierung "Teleskop zeigt nach Osten", auch wenn es schon etwas über den Meridian
/// nachgeführt wurde. Ost (0) melden manche Treiber auch, wenn sie die Seite nicht kennen; dann
/// entscheidet der Stundenwinkel. Grenzfall: echtes Pier Ost bei negativem Stundenwinkel (nach
/// einem vorgezogenen Flip) wird als "zeigt nach Osten" gewertet, dann flippt der Schwenk zurück.
pub fn pointing_side(pier_side: i32, ha_h: f64) -> f64 {
    if pier_side == 1 || ha_h < 0.0 { -1.0 } else { 1.0 }
}

/// Stundenwinkel des Ziels: Abstand zum Meridian aus der Einstellung, auf der Seite `side`.
pub fn target_ha_on_side(setting_ha_h: f64, side: f64) -> f64 {
    setting_ha_h.abs() * side.signum()
}

/// Liegt das Ziel auf der anderen Seite des Meridians als das Teleskop? Dann schwenkt eine
/// deutsche Montierung über den Meridian (Flip).
pub fn crosses_meridian(current_side: f64, target_ha_h: f64) -> bool {
    target_ha_h * current_side < 0.0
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
    fn target_stays_on_the_current_side() {
        // Teleskop zeigt nach Osten (Pier West): Ziel östlich, kein Flip
        let side = pointing_side(1, -2.0);
        assert_eq!(side, -1.0);
        assert!((target_ha_on_side(DEFAULT_TARGET_HA_H, side) + 0.25).abs() < 1e-12);
        // Pier West, aber schon über den Meridian nachgeführt: weiter östlich zielen (selbe Seite)
        assert_eq!(pointing_side(1, 0.4), -1.0);
        // Teleskop zeigt nach Westen (Pier Ost): Ziel westlich
        let side = pointing_side(0, 1.5);
        assert_eq!(side, 1.0);
        assert!((target_ha_on_side(DEFAULT_TARGET_HA_H, side) - 0.25).abs() < 1e-12);
        // Seite unbekannt: Stundenwinkel entscheidet
        assert_eq!(pointing_side(-1, -0.1), -1.0);
        assert_eq!(pointing_side(-1, 0.1), 1.0);
        // Flip-Erkennung
        assert!(crosses_meridian(1.0, -0.25));
        assert!(crosses_meridian(-1.0, 0.25));
        assert!(!crosses_meridian(-1.0, -0.25));
        assert!(!crosses_meridian(1.0, 0.0));
    }

    #[test]
    fn separation_basic() {
        assert!((separation_deg(0.0, 0.0, 0.0, 10.0) - 10.0).abs() < 1e-9);
        assert!((separation_deg(0.0, 0.0, 1.0, 0.0) - 15.0).abs() < 1e-9);
        assert!((separation_deg(23.9, 0.0, 0.1, 0.0) - 3.0).abs() < 1e-6);
    }
}
