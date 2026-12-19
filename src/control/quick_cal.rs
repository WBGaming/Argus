//! Achsen-Kalibrierung: Ablauf der Pulse und Kalibrierung während des Guidings.
//!
//! Der Kalibrier-Assistent und die Kalibrierung beim Guiding-Start ohne gültige Kalibrierung
//! nutzen denselben Ablauf ([`CalSchedule`]): Ost-Pulse, bis die Zielstrecke erreicht ist (wie
//! PHD2, mindestens [`CAL_MIN_PULSES`], höchstens [`CAL_MAX_PULSES`]), gleich viele zurück nach
//! West, dann DEC-Spiel freiräumen ([`BacklashClear`]), Nord-Pulse bis zur Zielstrecke und einer
//! mehr nach Süd (der erste verbraucht das Getriebespiel), jeweils gefolgt von Ruhebildern. Die
//! Pulslänge aus dem Rechner zielt auf [`CAL_NOMINAL_PULSES`] Pulse; stimmen Brennweite oder
//! Guide-Rate nicht, gleicht die Zahl der Pulse das aus. Reicht selbst die Höchstzahl nicht für
//! die halbe Zielstrecke ([`CAL_SHORT_FRACTION`]), beginnt die Kalibrierung mit doppelt so langen
//! Pulsen neu ([`longer_cal_pulse`]); PHD2 bricht in diesem Fall ab. Mit wenigen Sternen wird die
//! Zielstrecke länger ([`cal_target_for_stars`]).
//!
//! [`QuickCal`] misst die Bewegung nicht an einem einzelnen Stern, sondern an der fusionierten
//! Mehrstern-Ablage des laufenden Guidings. Fehlt in einem Bild die Messung (Wolke, Sternverlust),
//! wartet sie einfach auf das nächste Bild, statt abzubrechen.

/// Ruhebilder ohne Puls am Ende jeder Richtung der Achsen-Kalibrierung. Argus sendet den Puls,
/// sobald ein Bild ankommt; das nächste Bild belichtet dann oft schon und enthält nur einen Teil
/// der Bewegung, der Rest landet im übernächsten. Ohne Ruhebild wurde dieser Rest der nächsten
/// Richtung zugeschlagen: Guide-Rate und Brennweite kamen etwa 10 % zu klein heraus, das
/// Getriebespiel zu groß (gemessen im Simulator, 1 s Belichtung, 450-ms-Pulse).
pub const CAL_SETTLE_FRAMES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalDir {
    East,
    West,
    North,
    South,
}

/// Pulszahl, auf die der Pulslängen-Rechner zielt.
pub const CAL_NOMINAL_PULSES: usize = 4;
/// Mindestzahl Pulse für Ost und Nord (Richtung und Drift brauchen mehrere Messpunkte).
pub const CAL_MIN_PULSES: usize = 3;
/// Höchstzahl Pulse für Ost und Nord; danach gilt die Strecke, die erreicht wurde. Hoch genug,
/// dass auch eine etwa 7-fach zu kurze Pulslänge die Zielstrecke noch erreicht (PHD2: 60 Schritte
/// bei einer Pulslänge für etwa 12 Schritte).
pub const CAL_MAX_PULSES: usize = 30;
/// Unter diesem Anteil der Zielstrecke gilt eine Achse als zu kurz gemessen: Neustart mit
/// längeren Pulsen.
pub const CAL_SHORT_FRACTION: f64 = 0.5;
/// Obergrenze für die an die Sternzahl angepasste Zielstrecke (px).
pub const CAL_TARGET_MAX_PX: f64 = 40.0;

/// Zielstrecke (px) je nach Zahl der Kalibriersterne. Argus mittelt die Bewegung über mehrere
/// Sterne; mit nur einem oder zwei ist das Messrauschen größer, dann braucht es wie bei PHD2
/// (Standard 25 px, ein Stern) eine längere Strecke.
pub fn cal_target_for_stars(base_px: f64, stars: usize) -> f64 {
    let factor = match stars {
        0 | 1 => 2.0,
        2 => 1.6,
        3 | 4 => 1.3,
        _ => 1.0,
    };
    (base_px * factor).min(base_px.max(CAL_TARGET_MAX_PX))
}

/// Doppelte Pulslänge für einen Neustart, `None`, wenn schon die längste erreicht ist.
pub fn longer_cal_pulse(pulse_ms: u32, max_ms: u32) -> Option<u32> {
    (pulse_ms < max_ms).then(|| (pulse_ms * 2).min(max_ms))
}

impl CalDir {
    fn next(self) -> Option<CalDir> {
        match self {
            CalDir::East => Some(CalDir::West),
            CalDir::West => Some(CalDir::North),
            CalDir::North => Some(CalDir::South),
            CalDir::South => None,
        }
    }

    /// Pulsrichtung wie bei PulseGuide: RA 2 = Ost, 3 = West; DEC 0 = Nord, 1 = Süd.
    pub fn pulse(self, ms: u32) -> CalPulse {
        let (ra_dir, dec_dir) = match self {
            CalDir::East => (Some(2), None),
            CalDir::West => (Some(3), None),
            CalDir::North => (None, Some(0)),
            CalDir::South => (None, Some(1)),
        };
        CalPulse {
            ra_dir,
            ra_ms: if ra_dir.is_some() { ms } else { 0 },
            dec_dir,
            dec_ms: if dec_dir.is_some() { ms } else { 0 },
        }
    }
}

/// Ablauf der Achsen-Kalibrierung. Ein Teilschritt ist ein Kamerabild: `(Richtung, Index)`,
/// Index unter der Pulszahl heißt "Puls senden", darüber Ruhebild. Ost und Nord pulsen, bis die
/// Zielstrecke erreicht ist; West bekommt genauso viele Pulse wie Ost, Süd einen mehr als Nord.
#[derive(Debug, Clone)]
pub struct CalSchedule {
    /// Zielstrecke pro Achse, in der Einheit der Positionen (px oder Bogensekunden)
    target: f64,
    slot: Option<(CalDir, usize)>,
    started: bool,
    east_pulses: Option<usize>,
    north_pulses: Option<usize>,
}

impl CalSchedule {
    pub fn new(target: f64) -> Self {
        Self { target: target.max(0.0), slot: None, started: false, east_pulses: None, north_pulses: None }
    }

    /// Beginnt mit dem ersten Ost-Puls.
    pub fn start(&mut self) {
        self.started = true;
        self.slot = Some((CalDir::East, 0));
    }

    pub fn started(&self) -> bool {
        self.started
    }

    /// Alle Richtungen durchlaufen.
    pub fn finished(&self) -> bool {
        self.started && self.slot.is_none()
    }

    pub fn slot(&self) -> Option<(CalDir, usize)> {
        self.slot
    }

    /// Richtung des aktuellen Teilschritts.
    pub fn dir(&self) -> Option<CalDir> {
        self.slot.map(|(d, _)| d)
    }

    /// Pulszahl einer Richtung; `None`, solange sie noch nach der Strecke entschieden wird.
    pub fn pulses(&self, dir: CalDir) -> Option<usize> {
        match dir {
            CalDir::East | CalDir::West => self.east_pulses,
            CalDir::North => self.north_pulses,
            CalDir::South => self.north_pulses.map(|n| n + 1),
        }
    }

    /// Gesendete Pulse nach Ost bzw. Nord (für die Raten).
    pub fn ra_pulses(&self) -> usize {
        self.east_pulses.unwrap_or(CAL_NOMINAL_PULSES)
    }

    pub fn dec_pulses(&self) -> usize {
        self.north_pulses.unwrap_or(CAL_NOMINAL_PULSES)
    }

    /// Soll in diesem Teilschritt gepulst werden? Liefert die Richtung.
    pub fn pulse_dir(&self) -> Option<CalDir> {
        let (dir, i) = self.slot?;
        match self.pulses(dir) {
            None => Some(dir),
            Some(n) if i < n => Some(dir),
            Some(_) => None,
        }
    }

    /// (Puls-Nummer ab 1, Pulszahl oder `None` = bis zur Zielstrecke) für die Statusanzeige.
    pub fn pulse_progress(&self) -> Option<(usize, Option<usize>)> {
        let (dir, i) = self.slot?;
        self.pulse_dir().map(|_| (i + 1, self.pulses(dir)))
    }

    pub fn target(&self) -> f64 {
        self.target
    }

    /// Nächster Teilschritt. `moved`: bisher gemessene Strecke der aktuellen Richtung, inklusive
    /// des eben ausgewerteten Bildes.
    pub fn advance(&mut self, moved: f64) {
        let Some((dir, i)) = self.slot else {
            return;
        };
        match self.pulses(dir) {
            None => {
                // Bild nach dem Puls Nummer `sent`. Davon ist meist erst ein Teil angekommen
                // (der Rest folgt im nächsten Bild); die Hochrechnung nimmt 60 % an.
                let sent = i + 1;
                let per_pulse = moved.max(0.0) / (sent as f64 - 0.4);
                let expected = per_pulse * sent as f64;
                if sent < CAL_MAX_PULSES && (sent < CAL_MIN_PULSES || expected < self.target) {
                    self.slot = Some((dir, sent));
                } else {
                    match dir {
                        CalDir::North => self.north_pulses = Some(sent),
                        _ => self.east_pulses = Some(sent),
                    }
                    // erstes Ruhebild
                    self.slot = Some((dir, sent));
                }
            }
            Some(n) => {
                let next = i + 1;
                self.slot = if next < n + CAL_SETTLE_FRAMES {
                    Some((dir, next))
                } else {
                    dir.next().map(|d| (d, 0))
                };
            }
        }
    }

    /// Fortschritt 0..1, mit der Nennzahl für noch offene Richtungen.
    pub fn progress(&self) -> f32 {
        if self.finished() {
            return 1.0;
        }
        let Some((dir, i)) = self.slot else {
            return 0.0;
        };
        let len = |d: CalDir| {
            let open = if d == dir || (dir == CalDir::West && d == CalDir::East) { i + 1 } else { 0 };
            self.pulses(d).unwrap_or(CAL_NOMINAL_PULSES.max(open)) + CAL_SETTLE_FRAMES
        };
        let order = [CalDir::East, CalDir::West, CalDir::North, CalDir::South];
        let total: usize = order.iter().map(|&d| len(d)).sum();
        let done: usize = order.iter().take_while(|&&d| d != dir).map(|&d| len(d)).sum::<usize>() + i;
        (done as f32 / total.max(1) as f32).clamp(0.0, 1.0)
    }
}

/// Abschnitt der Achsen-Kalibrierung, zu dem ein Messpunkt gehört (Spur in der Mini-Ansicht).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalSegment {
    East,
    West,
    /// DEC-Getriebespiel freiräumen (Nord-Pulse, zählen nicht zur Messung)
    Clear,
    North,
    South,
}

impl CalSegment {
    /// Abschnitt eines Bildes in Richtung `dir` (vor dem Weiterzählen).
    pub fn of(dir: Option<CalDir>, clearing: bool) -> Self {
        if clearing {
            return CalSegment::Clear;
        }
        match dir {
            Some(CalDir::East) => CalSegment::East,
            Some(CalDir::West) => CalSegment::West,
            Some(CalDir::North) => CalSegment::North,
            Some(CalDir::South) | None => CalSegment::South,
        }
    }

    pub fn is_ra(self) -> bool {
        matches!(self, CalSegment::East | CalSegment::West)
    }
}

/// Gemessene Position (relativ zum Start) mit Abschnitt.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CalTrailPoint {
    pub x: f64,
    pub y: f64,
    pub seg: CalSegment,
}

/// Längste Pulszeit, die das Freiräumen des DEC-Spiels insgesamt nach Nord schicken darf.
pub const MAX_CLEAR_MS: u32 = 8000;

/// Antwort von [`BacklashClear::feed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearStep {
    /// Einen Nord-Puls senden.
    Pulse,
    /// Ruhebild: nichts senden.
    Wait,
    /// Fertig. In diesem Bild beginnt die Nord-Messung.
    Done,
}

/// DEC-Spiel vor der Nord-Messung freiräumen (wie "Clearing backlash" in PHD2).
///
/// Lief das DEC-Getriebe zuletzt nach Süden, verschwinden die ersten Nord-Pulse im Spiel: Die
/// Nord-Strecke kommt zu kurz heraus, damit auch die DEC-Rate und das daraus berechnete
/// Getriebespiel. Deshalb gehen vorher Nord-Pulse hinaus, bis sich die Sterne quer zur RA-Achse
/// um mindestens `threshold` bewegt haben (oder [`MAX_CLEAR_MS`] erreicht ist). Diese Bewegung
/// zählt nicht zur Messung. Danach folgen [`CAL_SETTLE_FRAMES`] Bilder ohne Puls, damit der Rest
/// des letzten Pulses nicht in die Nord-Messung fällt.
///
/// Positionen sind absolut, in beliebiger Einheit (px im Assistenten, Bogensekunden in QuickCal).
#[derive(Debug, Clone)]
pub struct BacklashClear {
    east_unit: Option<(f64, f64)>,
    drift_per_frame: (f64, f64),
    threshold: f64,
    pulse_ms: u32,
    max_pulses: usize,
    start: Option<(f64, f64)>,
    frames: usize,
    sent: usize,
    settle_left: Option<usize>,
    cleared: bool,
}

impl BacklashClear {
    /// `east`/`west`: aufsummierte Bewegung der Ost- und West-Abschnitte. Daraus kommen die
    /// RA-Richtung (Ost minus West) und die Drift pro Bild (Ost plus West, Pulse heben sich auf).
    /// `noise_floor`: Mindestschwelle über dem Messrauschen.
    /// `ra_pulses`: Pulse pro RA-Richtung.
    pub fn new(east: (f64, f64), west: (f64, f64), ra_pulses: usize, pulse_ms: u32, noise_floor: f64) -> Self {
        let ra = ((east.0 - west.0) / 2.0, (east.1 - west.1) / 2.0);
        let ra_len = ra.0.hypot(ra.1);
        let ra_pulses = ra_pulses.max(1);
        let section_frames = (ra_pulses + CAL_SETTLE_FRAMES) as f64;
        // Halber RA-Schritt pro Puls: die DEC-Rate ist meist gleich groß oder größer, einen
        // Puls nach dem Eingreifen ist die Schwelle also sicher erreicht.
        let ra_step = ra_len / ra_pulses as f64;
        let pulse_ms = pulse_ms.max(1);
        Self {
            east_unit: (ra_len > 1e-9).then(|| (ra.0 / ra_len, ra.1 / ra_len)),
            drift_per_frame: (
                (east.0 + west.0) / (2.0 * section_frames),
                (east.1 + west.1) / (2.0 * section_frames),
            ),
            threshold: (0.5 * ra_step).max(noise_floor),
            pulse_ms,
            max_pulses: (MAX_CLEAR_MS / pulse_ms).clamp(3, 40) as usize,
            start: None,
            frames: 0,
            sent: 0,
            settle_left: None,
            cleared: false,
        }
    }

    /// Neues Bild mit der aktuellen Position. Das erste Bild liefert den Startpunkt und den
    /// ersten Puls.
    pub fn feed(&mut self, pos: (f64, f64)) -> ClearStep {
        let Some(start) = self.start else {
            self.start = Some(pos);
            self.sent = 1;
            return ClearStep::Pulse;
        };
        self.frames += 1;
        if let Some(left) = self.settle_left.as_mut() {
            if *left == 0 {
                return ClearStep::Done;
            }
            *left -= 1;
            return ClearStep::Wait;
        }
        let d = (
            pos.0 - start.0 - self.drift_per_frame.0 * self.frames as f64,
            pos.1 - start.1 - self.drift_per_frame.1 * self.frames as f64,
        );
        // Quer zur RA-Achse: RA-Rauschen und Rest-Drift in RA lösen nichts aus
        let moved = match self.east_unit {
            Some(e) => (d.0 * e.1 - d.1 * e.0).abs(),
            None => d.0.hypot(d.1),
        };
        if moved >= self.threshold {
            self.cleared = true;
        } else if self.sent < self.max_pulses {
            self.sent += 1;
            return ClearStep::Pulse;
        }
        // Dieses Bild ist das erste Ruhebild
        self.settle_left = Some(CAL_SETTLE_FRAMES.saturating_sub(1));
        ClearStep::Wait
    }

    /// Hat sich der Stern bewegt? `false`: Grenze erreicht, Messung läuft trotzdem weiter.
    pub fn cleared(&self) -> bool {
        self.cleared
    }

    pub fn sent(&self) -> usize {
        self.sent
    }

    pub fn max_pulses(&self) -> usize {
        self.max_pulses
    }

    /// Gesendete Pulszeit nach Nord (ms).
    pub fn sent_ms(&self) -> u32 {
        self.sent as u32 * self.pulse_ms
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalPulse {
    pub ra_dir: Option<u8>,
    pub ra_ms: u32,
    pub dec_dir: Option<u8>,
    pub dec_ms: u32,
}

/// Ergebnis: Richtungen der Achsen auf dem Sensor (Einheitsvektoren) und gemessene Geschwindigkeiten.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuickCalResult {
    pub east_unit: (f64, f64),
    pub north_unit: (f64, f64),
    /// Sternbewegung bei RA-Pulsen (Bogensekunden pro Sekunde Pulszeit, Ost gegen West verrechnet).
    pub ra_as_per_s: f64,
    /// Sternbewegung bei DEC-Nord-Pulsen (Bogensekunden pro Sekunde Pulszeit).
    pub dec_as_per_s: f64,
    /// Winkel der Ost-Achse auf dem Sensor (Grad, 0..360).
    pub angle_deg: f64,
    /// Zurückgelegte Strecke pro Achse (Bogensekunden)
    pub ra_dist_as: f64,
    pub dec_dist_as: f64,
    /// DEC-Spiel vor der Nord-Messung freigeräumt (false: Grenze erreicht, ohne dass sich der Stern bewegte).
    pub dec_clear_ok: bool,
    /// Dafür gesendete Pulszeit nach Nord (ms).
    pub dec_clear_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum QuickCalFailure {
    /// Auch mit verlängerten Pulsen bewegt sich der Stern kaum (Montierung reagiert nicht).
    NoMotion,
    /// RA- und DEC-Richtung stehen nicht annähernd senkrecht aufeinander (Messung gestört).
    NotOrthogonal,
    /// Zu lange keine Sterne gemessen.
    StarsLost,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum QuickCalStep {
    Pulse(CalPulse),
    /// Ruhebild oder keine Messung: nichts senden.
    Wait,
    /// Pulse werden verlängert, die Messung beginnt neu.
    Restarted { pulse_ms: u32 },
    Done(QuickCalResult),
    Failed(QuickCalFailure),
}

/// Mindestbewegung pro Achse in Bogensekunden, damit die Richtung verlässlich ist.
const MIN_AXIS_MOTION_AS: f64 = 2.0;
/// Längster Puls beim automatischen Verlängern.
const MAX_PULSE_MS: u32 = 1600;
/// So viele Bilder hintereinander ohne Messung, dann Abbruch.
const MAX_MISSED_FRAMES: usize = 30;
/// |cos| des Winkels zwischen RA- und DEC-Richtung; 0.5 entspricht 60° bis 120°.
const MAX_AXIS_COS: f64 = 0.5;
/// Mindestschwelle beim Freiräumen des DEC-Spiels (Bogensekunden), über dem Rauschen der
/// fusionierten Mehrstern-Ablage.
const CLEAR_NOISE_FLOOR_AS: f64 = 1.0;

#[derive(Debug, Clone)]
pub struct QuickCal {
    pulse_ms: u32,
    /// Zielstrecke pro Achse (Bogensekunden)
    target_as: f64,
    schedule: CalSchedule,
    prev: Option<(f64, f64)>,
    east: (f64, f64),
    west: (f64, f64),
    north: (f64, f64),
    south: (f64, f64),
    missed: usize,
    clear: Option<BacklashClear>,
    clear_done: bool,
    clear_ok: bool,
    clear_ms: u32,
    /// Messpunkte (Bogensekunden auf dem Sensor, relativ zum Start)
    trail: Vec<CalTrailPoint>,
    trail_origin: (f64, f64),
}

impl QuickCal {
    /// `target_as`: Zielstrecke pro Achse in Bogensekunden.
    pub fn new(pulse_ms: u32, target_as: f64) -> Self {
        Self {
            pulse_ms: pulse_ms.clamp(100, MAX_PULSE_MS),
            target_as,
            schedule: CalSchedule::new(target_as),
            prev: None,
            east: (0.0, 0.0),
            west: (0.0, 0.0),
            north: (0.0, 0.0),
            south: (0.0, 0.0),
            missed: 0,
            clear: None,
            clear_done: false,
            clear_ok: true,
            clear_ms: 0,
            trail: Vec::new(),
            trail_origin: (0.0, 0.0),
        }
    }

    /// Zielstrecke pro Achse (Bogensekunden).
    pub fn target_as(&self) -> f64 {
        self.target_as
    }

    /// Messpunkte bisher (Bogensekunden auf dem Sensor, relativ zum Startpunkt).
    pub fn trail(&self) -> &[CalTrailPoint] {
        &self.trail
    }

    fn push_trail(&mut self, dx: f64, dy: f64, seg: CalSegment) {
        if self.trail.is_empty() {
            self.trail_origin = (dx, dy);
        }
        let (x0, y0) = self.trail_origin;
        self.trail.push(CalTrailPoint { x: dx - x0, y: dy - y0, seg });
    }

    /// Läuft gerade das Freiräumen des DEC-Spiels? Liefert (gesendete Pulse, Höchstzahl).
    pub fn clearing(&self) -> Option<(usize, usize)> {
        self.clear.as_ref().map(|c| (c.sent(), c.max_pulses()))
    }

    pub fn pulse_ms(&self) -> u32 {
        self.pulse_ms
    }

    /// Fortschritt 0..1 für die Anzeige.
    pub fn progress(&self) -> f32 {
        self.schedule.progress()
    }

    /// Bild ohne Sternmessung. Die Bewegung dieses Bildes landet im nächsten gemessenen Bild.
    pub fn missed_frame(&mut self) -> QuickCalStep {
        self.missed += 1;
        if self.missed >= MAX_MISSED_FRAMES {
            QuickCalStep::Failed(QuickCalFailure::StarsLost)
        } else {
            QuickCalStep::Wait
        }
    }

    /// Neues Bild mit der fusionierten Ablage aller Sterne auf dem Sensor (`dx`, `dy` in
    /// Bogensekunden, absolut gegenüber den Ankern).
    pub fn feed(&mut self, dx: f64, dy: f64) -> QuickCalStep {
        if !dx.is_finite() || !dy.is_finite() {
            return self.missed_frame();
        }
        self.missed = 0;
        let seg = CalSegment::of(Some(self.schedule.dir().unwrap_or(CalDir::East)), self.clear.is_some());
        self.push_trail(dx, dy, seg);
        let Some(prev) = self.prev.replace((dx, dy)) else {
            // Startpunkt merken, erster Ost-Puls
            self.schedule.start();
            return QuickCalStep::Pulse(CalDir::East.pulse(self.pulse_ms));
        };
        if let Some(clear) = self.clear.as_mut() {
            // Bewegung beim Freiräumen zählt nicht zur Messung
            match clear.feed((dx, dy)) {
                ClearStep::Pulse => return QuickCalStep::Pulse(CalDir::North.pulse(self.pulse_ms)),
                ClearStep::Wait => return QuickCalStep::Wait,
                ClearStep::Done => {
                    self.clear_ok = clear.cleared();
                    self.clear_ms = clear.sent_ms();
                    self.clear = None;
                    self.clear_done = true;
                    return self.slot_step();
                }
            }
        }
        let (ddx, ddy) = (dx - prev.0, dy - prev.1);
        let target = match self.schedule.dir() {
            Some(CalDir::East) => Some(&mut self.east),
            Some(CalDir::West) => Some(&mut self.west),
            Some(CalDir::North) => Some(&mut self.north),
            Some(CalDir::South) => Some(&mut self.south),
            None => None,
        };
        let moved = target.map(|v| {
            v.0 += ddx;
            v.1 += ddy;
            v.0.hypot(v.1)
        });
        self.schedule.advance(moved.unwrap_or(0.0));

        if self.schedule.slot() == Some((CalDir::North, 0)) && !self.clear_done {
            let mut clear = BacklashClear::new(
                self.east,
                self.west,
                self.schedule.ra_pulses(),
                self.pulse_ms,
                CLEAR_NOISE_FLOOR_AS,
            );
            let step = clear.feed((dx, dy));
            debug_assert_eq!(step, ClearStep::Pulse);
            self.clear = Some(clear);
            return QuickCalStep::Pulse(CalDir::North.pulse(self.pulse_ms));
        }
        self.slot_step()
    }

    /// Schritt für den aktuellen Teilschritt: Puls, Ruhebild oder Auswertung.
    fn slot_step(&mut self) -> QuickCalStep {
        if self.schedule.finished() {
            return self.finish();
        }
        match self.schedule.pulse_dir() {
            Some(dir) => QuickCalStep::Pulse(dir.pulse(self.pulse_ms)),
            None => QuickCalStep::Wait,
        }
    }

    fn finish(&mut self) -> QuickCalStep {
        let (ra_n, dec_n) = (self.schedule.ra_pulses(), self.schedule.dec_pulses());
        let ra_s = ra_n as f64 * self.pulse_ms as f64 / 1000.0;
        let dec_s = dec_n as f64 * self.pulse_ms as f64 / 1000.0;
        // Ost minus West: Pulsbewegung zählt doppelt, gleichmäßige Drift fällt heraus
        let ra = ((self.east.0 - self.west.0) / 2.0, (self.east.1 - self.west.1) / 2.0);
        // Ost plus West ist die Drift über einen RA-Abschnitt (Pulse heben sich auf); für den
        // Nord-Abschnitt auf dessen Länge in Bildern umrechnen. Süd bleibt außen vor (Getriebespiel).
        let frames_ratio = (dec_n + CAL_SETTLE_FRAMES) as f64 / (ra_n + CAL_SETTLE_FRAMES) as f64;
        let drift = (
            (self.east.0 + self.west.0) / 2.0 * frames_ratio,
            (self.east.1 + self.west.1) / 2.0 * frames_ratio,
        );
        let dec = (self.north.0 - drift.0, self.north.1 - drift.1);
        let ra_len = ra.0.hypot(ra.1);
        let dec_len = dec.0.hypot(dec.1);

        let no_motion = ra_len < MIN_AXIS_MOTION_AS || dec_len < MIN_AXIS_MOTION_AS;
        let short = ra_len.min(dec_len) < CAL_SHORT_FRACTION * self.target_as;
        if no_motion || short {
            if let Some(longer) = longer_cal_pulse(self.pulse_ms, MAX_PULSE_MS) {
                *self = QuickCal::new(longer, self.target_as);
                return QuickCalStep::Restarted { pulse_ms: longer };
            }
            if no_motion {
                return QuickCalStep::Failed(QuickCalFailure::NoMotion);
            }
            // Längste Pulse und trotzdem kurz, aber genug für eine Richtung: so nehmen
        }

        let e = (ra.0 / ra_len, ra.1 / ra_len);
        let n = (dec.0 / dec_len, dec.1 / dec_len);
        if (e.0 * n.0 + e.1 * n.1).abs() > MAX_AXIS_COS {
            return QuickCalStep::Failed(QuickCalFailure::NotOrthogonal);
        }
        let angle = e.1.atan2(e.0).to_degrees().rem_euclid(360.0);
        QuickCalStep::Done(QuickCalResult {
            east_unit: e,
            north_unit: n,
            ra_as_per_s: ra_len / ra_s.max(0.1),
            dec_as_per_s: dec_len / dec_s.max(0.1),
            angle_deg: if angle >= 359.95 { 0.0 } else { angle },
            ra_dist_as: ra_len,
            dec_dist_as: dec_len,
            dec_clear_ok: self.clear_ok,
            dec_clear_ms: self.clear_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulierte Montierung: Ost-Achse auf dem Sensor um `theta` gedreht, DEC optional gespiegelt,
    /// `rate` Bogensekunden pro Sekunde Pulszeit, Drift pro Bild, Wirkung zu 60 % im nächsten und
    /// 40 % im übernächsten Bild, gelegentlich fehlende Messungen. DEC-Getriebespiel `backlash_ms`:
    /// Nach jedem Richtungswechsel geht so viel Pulszeit verloren; das Getriebe lief zuletzt nach Süd.
    fn run(
        theta_deg: f64,
        mirror: bool,
        rate: f64,
        drift: (f64, f64),
        skip_every: usize,
        backlash_ms: f64,
    ) -> (QuickCalStep, usize) {
        let (s, c) = theta_deg.to_radians().sin_cos();
        let east = (c, s);
        let north = if mirror { (s, -c) } else { (-s, c) };
        let mut qc = QuickCal::new(450, 12.0);
        let mut pos = (0.3, -0.2);
        let mut pending = (0.0, 0.0);
        let mut frames = 0;
        let (mut engaged, mut slack) = (-1.0_f64, 0.0_f64);
        let mut step = qc.feed(pos.0, pos.1);
        loop {
            frames += 1;
            let mut now = pending;
            pending = (0.0, 0.0);
            if let QuickCalStep::Pulse(p) = step {
                let dec_sign = match p.dec_dir { Some(0) => 1.0, Some(1) => -1.0, _ => 0.0 };
                let mut dec_ms = p.dec_ms as f64;
                if dec_sign != 0.0 {
                    if dec_sign != engaged {
                        engaged = dec_sign;
                        slack = backlash_ms;
                    }
                    let lost = slack.min(dec_ms);
                    slack -= lost;
                    dec_ms -= lost;
                }
                let (ra_s, dec_s) = (
                    match p.ra_dir { Some(2) => p.ra_ms as f64 / 1000.0, Some(3) => -(p.ra_ms as f64) / 1000.0, _ => 0.0 },
                    dec_sign * dec_ms / 1000.0,
                );
                let mv = (rate * (ra_s * east.0 + dec_s * north.0), rate * (ra_s * east.1 + dec_s * north.1));
                now.0 += 0.6 * mv.0;
                now.1 += 0.6 * mv.1;
                pending = (0.4 * mv.0, 0.4 * mv.1);
            }
            pos.0 += now.0 + drift.0;
            pos.1 += now.1 + drift.1;
            step = if skip_every > 0 && frames % skip_every == 0 {
                qc.missed_frame()
            } else {
                qc.feed(pos.0, pos.1)
            };
            match step {
                QuickCalStep::Done(_) | QuickCalStep::Failed(_) => return (step, frames),
                _ if frames > 400 => panic!("no result"),
                _ => {}
            }
        }
    }

    fn angle_between(a: (f64, f64), b: (f64, f64)) -> f64 {
        (a.0 * b.1 - a.1 * b.0).atan2(a.0 * b.0 + a.1 * b.1).to_degrees().abs()
    }

    #[test]
    fn finds_rotated_and_mirrored_axes() {
        for &(theta, mirror) in &[(0.0, false), (90.0, false), (180.0, false), (-37.0, true), (135.0, true)] {
            let (step, _) = run(theta, mirror, 7.5, (0.05, -0.08), 0, 0.0);
            let QuickCalStep::Done(r) = step else { panic!("theta {theta}: {step:?}") };
            let (s, c) = (theta as f64).to_radians().sin_cos();
            let north = if mirror { (s, -c) } else { (-s, c) };
            assert!(angle_between(r.east_unit, (c, s)) < 2.0, "theta {theta} east {:?}", r.east_unit);
            assert!(angle_between(r.north_unit, north) < 2.0, "theta {theta} north {:?}", r.north_unit);
            assert!((r.ra_as_per_s - 7.5).abs() < 0.3, "rate {}", r.ra_as_per_s);
        }
    }

    #[test]
    fn missing_frames_only_delay_the_calibration() {
        let (step, frames) = run(60.0, false, 7.5, (0.0, 0.0), 3, 0.0);
        let QuickCalStep::Done(r) = step else { panic!("{step:?}") };
        assert!(angle_between(r.east_unit, (0.5, 60f64.to_radians().sin())) < 3.0);
        assert!(frames > 30, "frames {frames}");
    }

    #[test]
    fn dec_backlash_is_cleared_before_the_north_measurement() {
        // 900 ms Spiel = 2 von 4 Nord-Pulsen. Ohne Freiräumen käme die DEC-Rate bei der Hälfte heraus.
        for &(theta, drift) in &[(0.0, (0.0, 0.0)), (30.0, (0.04, -0.06)), (-120.0, (-0.05, 0.03))] {
            let (step, _) = run(theta, false, 7.5, drift, 0, 900.0);
            let QuickCalStep::Done(r) = step else { panic!("theta {theta}: {step:?}") };
            assert!(r.dec_clear_ok, "theta {theta}");
            assert!(r.dec_clear_ms >= 900, "theta {theta}: cleared after {} ms", r.dec_clear_ms);
            assert!((r.dec_as_per_s / 7.5 - 1.0).abs() < 0.03, "theta {theta}: dec {}", r.dec_as_per_s);
            let (s, c) = (theta as f64).to_radians().sin_cos();
            assert!(angle_between(r.north_unit, (-s, c)) < 2.0, "theta {theta} north {:?}", r.north_unit);
        }
        // Ohne Spiel kostet das Freiräumen nur wenige Pulse
        let (step, _) = run(30.0, false, 7.5, (0.0, 0.0), 0, 0.0);
        let QuickCalStep::Done(r) = step else { panic!("{step:?}") };
        assert!(r.dec_clear_ok && r.dec_clear_ms <= 2 * 450, "clear {} ms", r.dec_clear_ms);
    }

    #[test]
    fn backlash_clear_gives_up_and_settles() {
        // DEC rührt sich nicht: nach der Höchstzahl Pulse geben, dann Ruhebilder, dann fertig
        let mut bc = BacklashClear::new((8.0, 0.0), (-8.0, 0.0), 4, 450, 1.0);
        let mut pulses = 0;
        let mut step = bc.feed((0.0, 0.0));
        let mut waits = 0;
        for _ in 0..100 {
            match step {
                ClearStep::Pulse => pulses += 1,
                ClearStep::Wait => waits += 1,
                ClearStep::Done => break,
            }
            step = bc.feed((0.05, 0.02));
        }
        assert_eq!(step, ClearStep::Done);
        assert_eq!(pulses, bc.max_pulses());
        assert_eq!(pulses, (MAX_CLEAR_MS / 450) as usize);
        assert_eq!(waits, CAL_SETTLE_FRAMES);
        assert!(!bc.cleared());

        // Bewegung nur entlang RA löst nichts aus, quer dazu schon
        let mut bc = BacklashClear::new((8.0, 0.0), (-8.0, 0.0), 4, 450, 0.5);
        assert_eq!(bc.feed((0.0, 0.0)), ClearStep::Pulse);
        assert_eq!(bc.feed((5.0, 0.0)), ClearStep::Pulse);
        assert_eq!(bc.feed((5.0, 1.2)), ClearStep::Wait);
        assert!(bc.cleared());
    }

    #[test]
    fn slow_mount_gets_longer_pulses() {
        // 0.15"/s: selbst 12 x 450 ms ergeben nur 0.8" -> Pulse werden verlängert, dann klappt es
        let mut qc = QuickCal::new(450, 12.0);
        let mut pos = (0.0, 0.0);
        let mut step = qc.feed(0.0, 0.0);
        let mut restarted = false;
        for _ in 0..2000 {
            if let QuickCalStep::Pulse(p) = step {
                let ra = match p.ra_dir { Some(2) => 1.0, Some(3) => -1.0, _ => 0.0 } * p.ra_ms as f64 / 1000.0;
                let dec = match p.dec_dir { Some(0) => 1.0, Some(1) => -1.0, _ => 0.0 } * p.dec_ms as f64 / 1000.0;
                pos.0 += 0.15 * ra;
                pos.1 += 0.15 * dec;
            }
            step = qc.feed(pos.0, pos.1);
            match step {
                QuickCalStep::Restarted { pulse_ms } => {
                    restarted = true;
                    assert!(pulse_ms > 450);
                    step = qc.feed(pos.0, pos.1);
                }
                QuickCalStep::Done(r) => {
                    assert!(restarted);
                    assert!(angle_between(r.east_unit, (1.0, 0.0)) < 2.0);
                    return;
                }
                QuickCalStep::Failed(f) => panic!("{f:?}"),
                _ => {}
            }
        }
        panic!("no result");
    }

    /// Schedule mit verzögert ankommenden Pulsen (60 % sofort, 40 % im nächsten Bild) durchlaufen;
    /// liefert die Pulszahlen nach Ost und Nord.
    fn run_schedule(target: f64, per_pulse: f64) -> (usize, usize) {
        let mut sch = CalSchedule::new(target);
        sch.start();
        let (mut moved, mut pending, mut dir) = (0.0, 0.0, sch.dir());
        for _ in 0..200 {
            if sch.finished() {
                return (sch.ra_pulses(), sch.dec_pulses());
            }
            if sch.dir() != dir {
                dir = sch.dir();
                moved = 0.0;
                pending = 0.0;
            }
            let pulse = if sch.pulse_dir().is_some() { per_pulse } else { 0.0 };
            moved += pending + 0.6 * pulse;
            pending = 0.4 * pulse;
            sch.advance(moved);
        }
        panic!("schedule did not finish");
    }

    #[test]
    fn schedule_pulses_until_the_target_distance() {
        // Passende Pulslänge: 3"/Puls, Ziel 12" -> 4 Pulse
        assert_eq!(run_schedule(12.0, 3.0), (4, 4));
        // Pulslänge viel zu kurz (Brennweite falsch): mehr Pulse, aber gedeckelt
        let (ra, dec) = run_schedule(12.0, 1.5);
        assert!((8..=9).contains(&ra) && ra == dec, "{ra} {dec}");
        assert_eq!(run_schedule(12.0, 0.2), (CAL_MAX_PULSES, CAL_MAX_PULSES));
        // Pulslänge viel zu lang: trotzdem die Mindestzahl, damit Ausreißer nicht dominieren
        assert_eq!(run_schedule(12.0, 20.0), (CAL_MIN_PULSES, CAL_MIN_PULSES));
    }

    #[test]
    fn target_grows_with_few_stars() {
        assert_eq!(cal_target_for_stars(12.0, 8), 12.0);
        assert_eq!(cal_target_for_stars(12.0, 1), 24.0);
        assert!(cal_target_for_stars(12.0, 2) > cal_target_for_stars(12.0, 4));
        assert_eq!(cal_target_for_stars(30.0, 1), CAL_TARGET_MAX_PX);
        // Eine bewusst größere Zielstrecke wird nicht gekürzt
        assert_eq!(cal_target_for_stars(45.0, 1), 45.0);
        assert_eq!(longer_cal_pulse(450, 1600), Some(900));
        assert_eq!(longer_cal_pulse(1200, 1600), Some(1600));
        assert_eq!(longer_cal_pulse(1600, 1600), None);
    }

    #[test]
    fn short_pulses_reach_the_distance_without_restart() {
        // 0.5"/s x 450 ms = 0.225"/Puls bei Ziel 2": adaptiv mehr Pulse statt Neustart
        let mut qc = QuickCal::new(450, 2.0);
        let mut pos = (0.0, 0.0);
        let mut step = qc.feed(0.0, 0.0);
        let mut pulses = 0;
        for _ in 0..400 {
            if let QuickCalStep::Pulse(p) = step {
                pulses += 1;
                let ra = match p.ra_dir { Some(2) => 1.0, Some(3) => -1.0, _ => 0.0 } * p.ra_ms as f64 / 1000.0;
                let dec = match p.dec_dir { Some(0) => 1.0, Some(1) => -1.0, _ => 0.0 } * p.dec_ms as f64 / 1000.0;
                pos.0 += 0.5 * ra;
                pos.1 += 0.5 * dec;
            }
            step = qc.feed(pos.0, pos.1);
            match step {
                QuickCalStep::Restarted { .. } => panic!("restarted"),
                QuickCalStep::Done(r) => {
                    assert!(angle_between(r.east_unit, (1.0, 0.0)) < 2.0);
                    assert!((r.ra_as_per_s - 0.5).abs() < 0.05, "rate {}", r.ra_as_per_s);
                    assert!(pulses > 4 * CAL_NOMINAL_PULSES, "pulses {pulses}");
                    return;
                }
                QuickCalStep::Failed(f) => panic!("{f:?}"),
                _ => {}
            }
        }
        panic!("no result");
    }

    #[test]
    fn dead_mount_fails_instead_of_guessing() {
        let mut qc = QuickCal::new(450, 12.0);
        let mut step = qc.feed(0.0, 0.0);
        for i in 0..2000 {
            let jitter = 0.05 * ((i as f64) * 1.7).sin();
            step = match step {
                QuickCalStep::Failed(_) => break,
                _ => qc.feed(jitter, -jitter),
            };
        }
        assert_eq!(step, QuickCalStep::Failed(QuickCalFailure::NoMotion));
    }

    #[test]
    fn long_star_loss_aborts() {
        let mut qc = QuickCal::new(450, 12.0);
        qc.feed(0.0, 0.0);
        let mut last = QuickCalStep::Wait;
        for _ in 0..MAX_MISSED_FRAMES {
            last = qc.missed_frame();
        }
        assert_eq!(last, QuickCalStep::Failed(QuickCalFailure::StarsLost));
    }
}
