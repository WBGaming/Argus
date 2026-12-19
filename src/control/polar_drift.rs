//! Polausrichtung per Drift-Methode, ohne Blick auf den Pol und ohne Plate-Solving.
//!
//! Steht die Stundenachse um den kleinen Vektor `d = a·X + b·E` neben dem Himmelspol (`X`: vom
//! Pol entlang des Meridians Richtung Zenit, `E`: Ost), dreht die Montierung das Teleskop um
//! eine etwas andere Achse als der Himmel die Sterne. Relativ zum Stern wandert das Teleskop
//! dann in Deklination mit
//!
//! ```text
//! dDec/dt = ω · (a · sin H + b · cos H)        (ω = siderische Rate, H = Stundenwinkel)
//! ```
//!
//! unabhängig von der Deklination des Sterns. Am Meridian (H = 0) misst die Drift nur den
//! Azimutfehler `b`, bei H = ±6 h nur den Höhenfehler `a`. Zwei Messungen mit mindestens etwa
//! 2 h Abstand im Stundenwinkel bestimmen beide. RA wird während der Messung weiter geführt,
//! nur die DEC-Pulse ruhen, damit der Stern im Bild bleibt.
//!
//! Vorzeichen: `dec` ist die DEC-Ablage des Guiders (`sensor_to_mount`), positiv heißt: der
//! Stern liegt im Bild so, wie ihn ein Nord-Puls verschiebt, das Teleskop steht also nördlich
//! des Sterns. Nord-Puls = +Dec am Himmel (ASCOM/Alpaca/INDI).
//!
//! Halbkugel: `a`, `b` beziehen sich auf die nordpolwärts zeigende Achsrichtung. `solve` rechnet
//! sie auf den sichtbaren Pol um (im Süden der Südpol, Vorzeichen beider Achsen dreht sich), das
//! Ergebnis heißt also auf beiden Halbkugeln "Achse zu hoch" bzw. "zu weit östlich".

/// Siderische Rotationsrate der Erde (rad/s).
pub const SIDEREAL_RAD_S: f64 = 7.292_115_9e-5;
/// Mindestdauer einer Messung (s).
pub const MIN_DURATION_S: f64 = 120.0;
/// Danach endet eine Messung von selbst (s).
pub const MAX_DURATION_S: f64 = 360.0;
/// Die ersten Sekunden nach dem Start zählen nicht (letzter DEC-Puls, Spiel).
pub const SETTLE_S: f64 = 5.0;
/// Mindestabstand zweier Messungen im Stundenwinkel für die volle Lösung (h).
pub const MIN_HA_SPREAD_H: f64 = 1.6;

#[derive(Debug, Clone, Default)]
pub struct DriftRun {
    start_s: Option<f64>,
    t: Vec<f64>,
    dec: Vec<f64>,
}

impl DriftRun {
    pub fn new() -> Self {
        Self::default()
    }

    /// `t_s` monotone Zeit (s), `dec_as` DEC-Ablage (").
    pub fn push(&mut self, t_s: f64, dec_as: f64) {
        if !t_s.is_finite() || !dec_as.is_finite() {
            return;
        }
        let start = *self.start_s.get_or_insert(t_s);
        if t_s - start >= SETTLE_S {
            self.t.push(t_s);
            self.dec.push(dec_as);
        }
    }

    /// Gemessene Dauer (s), inklusive Einschwingzeit.
    pub fn duration_s(&self) -> f64 {
        match (self.start_s, self.t.last()) {
            (Some(a), Some(b)) => b - a,
            _ => 0.0,
        }
    }

    pub fn frames(&self) -> usize {
        self.t.len()
    }

    /// Geradenfit: (Steigung "/s, Standardfehler "/s). Der Fehler berücksichtigt die
    /// Korrelation aufeinanderfolgender Bilder (Seeing ist bei kurzer Belichtung nicht weiß).
    pub fn fit(&self) -> Option<(f64, f64)> {
        let n = self.t.len();
        if n < 10 {
            return None;
        }
        let nf = n as f64;
        let mt = self.t.iter().sum::<f64>() / nf;
        let my = self.dec.iter().sum::<f64>() / nf;
        let (mut sxy, mut sxx) = (0.0, 0.0);
        for (t, y) in self.t.iter().zip(&self.dec) {
            sxy += (t - mt) * (y - my);
            sxx += (t - mt) * (t - mt);
        }
        if sxx <= 0.0 {
            return None;
        }
        let slope = sxy / sxx;
        let res: Vec<f64> = self
            .t
            .iter()
            .zip(&self.dec)
            .map(|(t, y)| y - my - slope * (t - mt))
            .collect();
        let ss = res.iter().map(|r| r * r).sum::<f64>();
        let var = ss / (nf - 2.0);
        let rho = if ss > 0.0 {
            (res.windows(2).map(|w| w[0] * w[1]).sum::<f64>() / ss).clamp(0.0, 0.95)
        } else {
            0.0
        };
        let inflate = (1.0 + rho) / (1.0 - rho);
        Some((slope, (var / sxx * inflate).sqrt()))
    }

    /// Fertige Messung an der Position (Stundenwinkel h, Dec °).
    pub fn finish(&self, ha_h: f64, dec_deg: f64) -> Option<DriftMeasurement> {
        if self.duration_s() < MIN_DURATION_S * 0.5 {
            return None;
        }
        let (rate, sigma) = self.fit()?;
        Some(DriftMeasurement {
            ha_h,
            dec_deg,
            rate_as_s: rate,
            sigma_as_s: sigma.max(1e-5),
            duration_s: self.duration_s(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DriftMeasurement {
    pub ha_h: f64,
    pub dec_deg: f64,
    /// DEC-Drift des Teleskops relativ zum Stern ("/s, positiv = nach Norden)
    pub rate_as_s: f64,
    pub sigma_as_s: f64,
    pub duration_s: f64,
}

impl DriftMeasurement {
    pub fn rate_as_min(&self) -> f64 {
        self.rate_as_s * 60.0
    }
}

/// Was sich aus den Messungen bestimmen lässt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PolarSolution {
    /// Höhe und Azimut (Bogenminuten am Himmel, mit 1-σ-Fehler)
    Full { alt: Axis, az: Axis },
    /// Nur Azimut (eine Messung nahe dem Meridian, Höhenfehler als 0 angenommen)
    AzimuthOnly(Axis),
    /// Nur Höhe (eine Messung weit vom Meridian, Azimutfehler als 0 angenommen)
    AltitudeOnly(Axis),
    /// Position(en) erlauben keine Trennung: weiter vom Meridian / zweite Position messen
    NeedSecondPosition,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Axis {
    /// Fehler in Bogenminuten am Himmel. Höhe: positiv = Achse zu hoch.
    /// Azimut: positiv = Achse zeigt zu weit nach Osten.
    pub arcmin: f64,
    pub sigma_arcmin: f64,
}

impl Axis {
    /// Drehwinkel an der Azimutschraube (Bogenminuten): Himmelswinkel / cos(Polhöhe).
    pub fn az_knob_arcmin(&self, latitude_deg: f64) -> f64 {
        self.arcmin / latitude_deg.to_radians().cos().abs().max(0.1)
    }
}

fn ha_rad(ha_h: f64) -> f64 {
    (ha_h * 15.0).to_radians()
}

/// Löst die Messungen nach Achsfehlern auf. `south`: Südhalbkugel.
pub fn solve(meas: &[DriftMeasurement], south: bool) -> PolarSolution {
    let s = if south { -1.0 } else { 1.0 };
    let to_axis = |v_as: f64, sig_as: f64| Axis {
        arcmin: s * v_as / 60.0,
        sigma_arcmin: sig_as / 60.0,
    };
    let spread = meas.iter().enumerate().any(|(i, m)| {
        meas[i + 1..]
            .iter()
            .any(|o| ha_rad(m.ha_h - o.ha_h).sin().abs() >= ha_rad(MIN_HA_SPREAD_H).sin())
    });
    if spread {
        // Gewichtete kleinste Quadrate: r_i/ω = a·sin H_i + b·cos H_i
        let (mut aa, mut ab, mut bb, mut ya, mut yb) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for m in meas {
            let (sh, ch) = ha_rad(m.ha_h).sin_cos();
            let r = m.rate_as_s / SIDEREAL_RAD_S;
            let w = (SIDEREAL_RAD_S / m.sigma_as_s).powi(2);
            aa += w * sh * sh;
            ab += w * sh * ch;
            bb += w * ch * ch;
            ya += w * sh * r;
            yb += w * ch * r;
        }
        let det = aa * bb - ab * ab;
        if det > 0.0 {
            let a = (bb * ya - ab * yb) / det;
            let b = (aa * yb - ab * ya) / det;
            return PolarSolution::Full {
                alt: to_axis(a, (bb / det).sqrt()),
                az: to_axis(b, (aa / det).sqrt()),
            };
        }
    }
    // Eine Achse allein: die genaueste Messung, die klar eine Achse sieht
    let best = |pick: fn(f64) -> f64| {
        meas.iter()
            .filter(|m| pick(ha_rad(m.ha_h)).abs() >= 0.85)
            .min_by(|x, y| x.sigma_as_s.total_cmp(&y.sigma_as_s))
            .map(|m| {
                let k = pick(ha_rad(m.ha_h)) * SIDEREAL_RAD_S;
                to_axis(m.rate_as_s / k, m.sigma_as_s / k.abs())
            })
    };
    if let Some(az) = best(f64::cos) {
        PolarSolution::AzimuthOnly(az)
    } else if let Some(alt) = best(f64::sin) {
        PolarSolution::AltitudeOnly(alt)
    } else {
        PolarSolution::NeedSecondPosition
    }
}

/// Empfohlener Stundenwinkel (h) der nächsten Messung, immer auf der Seite, auf die das Teleskop
/// zeigt (kein Meridian-Flip): zuerst nahe dem Meridian, danach 3 h davon entfernt.
pub fn next_ha_h(meas: &[DriftMeasurement], side: f64) -> f64 {
    if meas.is_empty() {
        return 0.5 * side.signum();
    }
    let near_meridian = meas.iter().any(|m| m.ha_h.abs() < 1.5);
    let far = meas.iter().any(|m| m.ha_h.abs() >= 2.0);
    if near_meridian && !far {
        3.0 * side.signum()
    } else if far && !near_meridian {
        0.5 * side.signum()
    } else {
        3.0 * side.signum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::dec_gate::tests::Noise;

    type V = [f64; 3];
    fn add(a: V, b: V) -> V {
        [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
    }
    fn scale(a: V, k: f64) -> V {
        [a[0] * k, a[1] * k, a[2] * k]
    }
    fn dot(a: V, b: V) -> f64 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }
    fn cross(a: V, b: V) -> V {
        [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
    }
    fn norm(a: V) -> V {
        scale(a, 1.0 / dot(a, a).sqrt())
    }
    /// Rodrigues: Drehung von `v` um die Einheitsachse `k` um `ang` (rechtshändig).
    fn rot(v: V, k: V, ang: f64) -> V {
        let (s, c) = ang.sin_cos();
        add(add(scale(v, c), scale(cross(k, v), s)), scale(k, dot(k, v) * (1.0 - c)))
    }

    /// Unabhängige Simulation im Horizontsystem (x Ost, y Nord, z Zenit): der Himmel dreht um
    /// den wahren Pol, das Teleskop um die verstellte Stundenachse. Gemessen wird die Ablage
    /// Teleskop minus Stern entlang der wahren Nordrichtung am Stern, wie sie der Guider über
    /// die Kalibrierung sieht. `alt_as`/`az_as`: Fehler des sichtbaren Pols (Höhe, Ost).
    fn simulate(lat: f64, alt_as: f64, az_as: f64, ha_h: f64, dec: f64, secs: f64, seeing: f64, seed: u64) -> DriftMeasurement {
        let phi = lat.to_radians();
        let ncp = [0.0, phi.cos(), phi.sin()];
        let x = [0.0, -phi.sin(), phi.cos()];
        let e = [1.0, 0.0, 0.0];
        let south = lat < 0.0;
        // Sichtbarer Pol und Achse: im Süden zeigt die Achse zum Südpol (-ncp)
        let pole = if south { scale(ncp, -1.0) } else { ncp };
        let k = std::f64::consts::PI / 180.0 / 3600.0;
        // `x` hebt auf beiden Halbkugeln den sichtbaren Pol Richtung Zenit
        let axis_vis = norm(add(pole, add(scale(x, alt_as * k), scale(e, az_as * k))));
        // Der Himmel dreht um +ncp mit -ω; die Montierung genauso um ihre Achse
        let axis_n = if south { scale(axis_vis, -1.0) } else { axis_vis };
        // Stern bei (H, δ) im Äquatorsystem: X = Äquator am Meridian, W = West
        let (hr, dr) = (ha_rad(ha_h), dec.to_radians());
        let w = [-1.0, 0.0, 0.0];
        let s0 = add(scale(add(scale(x, hr.cos()), scale(w, hr.sin())), dr.cos()), scale(ncp, dr.sin()));
        let mut run = DriftRun::new();
        let mut noise = Noise::new(seed);
        let mut t = 0.0;
        while t <= secs {
            let star = rot(s0, ncp, -SIDEREAL_RAD_S * t);
            let tel = rot(s0, axis_n, -SIDEREAL_RAD_S * t);
            let north = norm(add(ncp, scale(star, -dot(star, ncp))));
            let off_as = dot(add(tel, scale(star, -1.0)), north) / k;
            run.push(t, off_as + seeing * noise.gauss());
            t += 2.0;
        }
        run.finish(ha_h, dec).unwrap()
    }

    #[test]
    fn simulation_matches_the_drift_formula() {
        // Reiner Azimutfehler am Meridian, reiner Höhenfehler bei H = 6 h
        let m = simulate(50.0, 0.0, 600.0, 0.0, 10.0, 300.0, 0.0, 1);
        assert!((m.rate_as_s - SIDEREAL_RAD_S * 600.0).abs() < 1e-4, "az {}", m.rate_as_s);
        let m = simulate(50.0, 600.0, 0.0, 6.0, 10.0, 300.0, 0.0, 1);
        assert!((m.rate_as_s - SIDEREAL_RAD_S * 600.0).abs() < 1e-4, "alt {}", m.rate_as_s);
        // Deklination spielt keine Rolle
        let lo = simulate(50.0, 300.0, 400.0, 2.0, -20.0, 300.0, 0.0, 1);
        let hi = simulate(50.0, 300.0, 400.0, 2.0, 60.0, 300.0, 0.0, 1);
        assert!((lo.rate_as_s - hi.rate_as_s).abs() < 2e-4, "{} vs {}", lo.rate_as_s, hi.rate_as_s);
    }

    #[test]
    fn two_positions_recover_altitude_and_azimuth_in_both_hemispheres() {
        for (lat, alt, az) in [(50.0, 480.0, -300.0), (48.0, -200.0, 700.0), (-33.0, 480.0, -300.0), (-25.0, -350.0, 250.0)] {
            let m1 = simulate(lat, alt, az, 0.3, 5.0, 240.0, 0.8, 7);
            let m2 = simulate(lat, alt, az, 3.0, 5.0, 240.0, 0.8, 8);
            let PolarSolution::Full { alt: a, az: b } = solve(&[m1, m2], lat < 0.0) else {
                panic!("no full solution")
            };
            let (ea, eb) = (a.arcmin - alt / 60.0, b.arcmin - az / 60.0);
            assert!(ea.abs() < 4.0 * a.sigma_arcmin + 0.2, "lat {lat}: alt {} vs {} ± {}", a.arcmin, alt / 60.0, a.sigma_arcmin);
            assert!(eb.abs() < 4.0 * b.sigma_arcmin + 0.2, "lat {lat}: az {} vs {} ± {}", b.arcmin, az / 60.0, b.sigma_arcmin);
            assert!(a.sigma_arcmin < 1.5 && b.sigma_arcmin < 1.0, "sigma {} {}", a.sigma_arcmin, b.sigma_arcmin);
        }
    }

    #[test]
    fn single_position_gives_one_axis() {
        let m = simulate(50.0, 0.0, 420.0, 0.2, 0.0, 240.0, 0.5, 3);
        let PolarSolution::AzimuthOnly(az) = solve(&[m], false) else { panic!() };
        assert!((az.arcmin - 7.0).abs() < 0.5, "az {}", az.arcmin);
        let m = simulate(50.0, 420.0, 0.0, -5.5, 0.0, 240.0, 0.5, 3);
        let PolarSolution::AltitudeOnly(alt) = solve(&[m], false) else { panic!() };
        assert!((alt.arcmin - 7.0).abs() < 0.5, "alt {}", alt.arcmin);
        let m = simulate(50.0, 420.0, 0.0, 3.0, 0.0, 240.0, 0.5, 3);
        assert_eq!(solve(&[m], false), PolarSolution::NeedSecondPosition);
        assert_eq!(next_ha_h(&[m], -1.0), -0.5);
    }

    #[test]
    fn correlated_noise_widens_the_error_bar() {
        let mut white = DriftRun::new();
        let mut red = DriftRun::new();
        let mut n = Noise::new(5);
        let mut ar = 0.0;
        for i in 0..300 {
            let t = i as f64;
            white.push(t, n.gauss());
            ar = 0.9 * ar + 0.44 * n.gauss();
            red.push(t, ar);
        }
        let (_, sw) = white.fit().unwrap();
        let (_, sr) = red.fit().unwrap();
        assert!(sr > 2.0 * sw * 0.5, "white {sw} red {sr}");
        assert!(white.finish(0.0, 0.0).is_some());
        assert!(DriftRun::new().finish(0.0, 0.0).is_none());
    }
}
