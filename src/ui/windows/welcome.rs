//! Willkommens-Tour beim ersten Start: abgedunkelter Hintergrund, pulsierend markiertes
//! Bedienelement, Erklär-Karte daneben und das Argus-Auge, das jeweils auf das erklärte
//! Element blickt. Über den Hilfe-Tab jederzeit erneut startbar.

use crate::ui::i18n::{UiLanguage, detect_system_language, t};
use crate::ui::{ActiveTab, ArgusApp};
use eframe::egui::{self, Align2, Color32, Id, LayerId, Order, Pos2, Rect, Stroke, Vec2};
use std::collections::HashMap;

/// Bedienelemente, auf die die Tour zeigen kann (Positionen werden beim Zeichnen gemerkt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::ui) enum TourAnchor {
    Eye,
    Cloud,
    TabHardware,
    TabAi,
    TabWizard,
    TabHelp,
    Settings,
    SidebarCapture,
    Graph,
}

/// Sonderinhalt einer Tour-Karte.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StepExtra {
    None,
    LanguagePicker,
    AutoCheckToggle,
    Finish,
}

struct TourStep {
    anchor: Option<TourAnchor>,
    extra: StepExtra,
    title: (&'static str, &'static str),
    body: (&'static str, &'static str),
}

const STEPS: &[TourStep] = &[
    TourStep {
        anchor: None,
        extra: StepExtra::LanguagePicker,
        title: ("Welcome to Argus!", "Willkommen bei Argus!"),
        body: (
            "Hi, I'm Argus, your AI multi-star autoguider. In under a minute I'll show you where to get the AI models, how to connect your hardware and how to start guiding.\n\nFirst things first: which language would you like?",
            "Hallo, ich bin Argus, dein KI-Mehrstern-Autoguider. In unter einer Minute zeige ich dir, wo du die KI-Modelle bekommst, wie du deine Hardware verbindest und wie du das Guiding startest.\n\nZuerst das Wichtigste: Welche Sprache möchtest du?",
        ),
    },
    TourStep {
        anchor: Some(TourAnchor::Eye),
        extra: StepExtra::None,
        title: ("This is my eye", "Das ist mein Auge"),
        body: (
            "It always shows what I'm doing: closed means idle, open ice-blue means guiding, amber means I'm bridging clouds or a slew, and red means something needs your attention (click the eye to dismiss it).\n\nDuring this tour it looks at whatever I'm explaining.",
            "Es zeigt dir immer, was ich gerade tue: geschlossen heißt Ruhe, offen in Eisblau heißt Guiding, Bernstein heißt, ich überbrücke Wolken oder einen Schwenk, und Rot heißt, etwas braucht deine Aufmerksamkeit (Klick aufs Auge setzt es zurück).\n\nWährend dieser Tour schaut es immer dorthin, wo ich gerade etwas erkläre.",
        ),
    },
    TourStep {
        anchor: Some(TourAnchor::Cloud),
        extra: StepExtra::AutoCheckToggle,
        title: ("Up here: your AI models", "Hier oben: deine KI-Modelle"),
        body: (
            "Click the cloud button up here to download the neural models. Argus V4.6 Pro is the recommended choice for most PCs.\n\nArgus never goes online on its own. It only contacts models.argusguiding.com after you click. If you prefer, you can allow an automatic check at startup:",
            "Mit einem Klick auf den Wolken-Button hier oben lädst du die neuronalen Modelle herunter. Argus V4.6 Pro ist für die meisten PCs die empfohlene Wahl.\n\nArgus geht nie von selbst online. Erst nach deinem Klick wird models.argusguiding.com kontaktiert. Wenn du möchtest, kannst du eine automatische Prüfung beim Start erlauben:",
        ),
    },
    TourStep {
        anchor: Some(TourAnchor::TabHardware),
        extra: StepExtra::None,
        title: ("Connect your hardware here", "Hier verbindest du deine Hardware"),
        body: (
            "Guide camera, mount and optional rotator. Argus talks natively to ZWO, QHY, Player One, ToupTek (Omegon, Altair, Ogma), SVBONY, Starlight Xpress and Moravian cameras, plus ASCOM Alpaca, ASCOM (Windows), INDI and ST-4 via the camera.\n\nAlso enter focal length and pixel size so I can measure in arcseconds.",
            "Guide-Kamera, Montierung und optional ein Rotator. Argus spricht direkt mit Kameras von ZWO, QHY, Player One, ToupTek (Omegon, Altair, Ogma), SVBONY, Starlight Xpress und Moravian sowie über ASCOM Alpaca, ASCOM (Windows), INDI und ST-4 über die Kamera.\n\nTrage außerdem Brennweite und Pixelgröße ein, damit ich in Bogensekunden messen kann.",
        ),
    },
    TourStep {
        anchor: Some(TourAnchor::SidebarCapture),
        extra: StepExtra::None,
        title: ("Loop, pick stars, guide", "Loop, Sterne, Guiding"),
        body: (
            "Start the loop to see live frames. I pick a swarm of suitable guide stars myself. Left-click a star to inspect it, right-click to scan for candidates or add it to the swarm.\n\nWhen you're happy, press Start Guiding.",
            "Starte den Loop, um Live-Bilder zu sehen. Einen ganzen Schwarm passender Leitsterne suche ich selbst aus. Linksklick auf einen Stern zeigt Details, Rechtsklick scannt nach Kandidaten oder nimmt ihn in den Schwarm auf.\n\nWenn alles passt, drückst du auf Guiding starten.",
        ),
    },
    TourStep {
        anchor: Some(TourAnchor::TabWizard),
        extra: StepExtra::None,
        title: ("Calibrate once", "Einmal kalibrieren"),
        body: (
            "The wizard learns your setup in four phases: sensor and hot pixels, seeing, mount axes and periodic error (PPEC).\n\nRun it once per setup, ideally near the meridian and the celestial equator. After a meridian flip I adapt the calibration automatically.",
            "Der Assistent lernt dein Setup in vier Phasen: Sensor und Hotpixel, Seeing, Montierungsachsen und periodischer Fehler (PPEC).\n\nFühre ihn einmal pro Setup aus, am besten nahe Meridian und Himmelsäquator. Nach einem Meridian-Flip passe ich die Kalibrierung automatisch an.",
        ),
    },
    TourStep {
        anchor: Some(TourAnchor::TabAi),
        extra: StepExtra::None,
        title: ("Choose your AI", "Wähle deine KI"),
        body: (
            "Here you pick the Stage-1 star model and tune swarm fusion, the temporal corrector and PPEC.\n\nRule of thumb: Pro for most PCs, Flash or Flash Lite for mini PCs and Raspberry Pi, Ultra for fast desktop CPUs. The Performance tab tells you what your machine can handle.",
            "Hier wählst du das Stern-Modell der Stufe 1 und stellst Schwarm-Fusion, zeitlichen Korrektor und PPEC ein.\n\nFaustregel: Pro für die meisten PCs, Flash oder Flash Lite für Mini-PCs und Raspberry Pi, Ultra für schnelle Desktop-CPUs. Der Tab Performance zeigt dir, was dein Rechner schafft.",
        ),
    },
    TourStep {
        anchor: Some(TourAnchor::Graph),
        extra: StepExtra::None,
        title: ("Watch your guiding", "Behalte dein Guiding im Blick"),
        body: (
            "The graph shows RA and DEC error and every correction pulse in real time. The full pulse log is one click away.\n\nN.I.N.A. and other PHD2 clients connect automatically on port 4400.",
            "Der Graph zeigt RA- und DEC-Abweichung sowie jeden Korrekturimpuls in Echtzeit. Das komplette Pulse-Log ist nur einen Klick entfernt.\n\nN.I.N.A. und andere PHD2-Clients verbinden sich automatisch über Port 4400.",
        ),
    },
    TourStep {
        anchor: Some(TourAnchor::TabHelp),
        extra: StepExtra::None,
        title: ("Questions?", "Fragen?"),
        body: (
            "The Help tab answers the most common questions, from first light to troubleshooting, and lets you restart this tour at any time.",
            "Der Hilfe-Tab beantwortet die häufigsten Fragen, vom ersten Licht bis zur Fehlersuche, und startet diese Tour jederzeit neu.",
        ),
    },
    TourStep {
        anchor: None,
        extra: StepExtra::Finish,
        title: ("Clear skies!", "Klaren Himmel!"),
        body: (
            "That's it. Download the models with the cloud button, connect your hardware, and let's get guiding.",
            "Das war's schon. Lade die Modelle über den Wolken-Button, verbinde deine Hardware und los geht's mit dem Guiding.",
        ),
    },
];

const ACCENT: Color32 = Color32::from_rgb(108, 182, 230);
const CARD_BG: Color32 = Color32::from_rgb(17, 21, 29);
const CARD_W: f32 = 380.0;

pub(in crate::ui) struct WelcomeTour {
    pub(in crate::ui) active: bool,
    step: usize,
    anchors: HashMap<TourAnchor, Rect>,
    card_rect: Option<Rect>,
    detected_lang: UiLanguage,
}

impl WelcomeTour {
    pub(in crate::ui) fn new(active: bool) -> Self {
        Self {
            active,
            step: 0,
            anchors: HashMap::new(),
            card_rect: None,
            detected_lang: detect_system_language(),
        }
    }

    /// Merkt sich die Bildschirmposition eines Bedienelements für die Markierung.
    pub(in crate::ui) fn set_anchor(&mut self, anchor: TourAnchor, rect: Rect) {
        if self.active {
            self.anchors.insert(anchor, rect);
        }
    }

    /// Startet die Tour von vorn (Hilfe-Tab).
    pub(in crate::ui) fn restart(&mut self) {
        self.active = true;
        self.step = 0;
        self.card_rect = None;
    }

    fn current_anchor_rect(&self) -> Option<Rect> {
        STEPS[self.step]
            .anchor
            .and_then(|a| self.anchors.get(&a).copied())
    }

    /// Blickrichtung des Kopfzeilen-Auges (SVG-Einheiten) auf das erklärte Element bzw. die Karte.
    pub(in crate::ui) fn eye_gaze(&self) -> Option<(f32, f32)> {
        if !self.active {
            return None;
        }
        let eye = self.anchors.get(&TourAnchor::Eye)?.center();
        let target = match STEPS[self.step].anchor {
            Some(TourAnchor::Eye) | None => self.card_rect?.center(),
            Some(_) => self.current_anchor_rect()?.center(),
        };
        let d = target - eye;
        let len = d.length();
        if len < 1.0 {
            return Some((0.0, 0.0));
        }
        let reach = (len / 120.0).min(1.0);
        Some((d.x / len * 80.0 * reach, d.y / len * 36.0 * reach))
    }
}

/// Aktion aus der Tour-Karte (nach dem Zeichnen ausgeführt, um Borrow-Konflikte zu vermeiden).
enum TourAction {
    Next,
    Back,
    Skip,
    Finish,
    Language(UiLanguage),
    AutoCheck(bool),
}

/// Platziert die Karte neben dem markierten Element: rechts neben hohen/linken Bereichen,
/// über Elementen in der unteren Bildschirmhälfte, sonst darunter.
fn card_placement(anchor: Option<Rect>, screen: Rect) -> (Pos2, Align2) {
    let Some(a) = anchor else {
        return (screen.center(), Align2::CENTER_CENTER);
    };
    if a.height() > 120.0 && a.max.x < screen.center().x {
        (Pos2::new(a.max.x + 18.0, a.min.y + 24.0), Align2::LEFT_TOP)
    } else if a.center().y > screen.center().y {
        (Pos2::new(a.center().x, a.min.y - 18.0), Align2::CENTER_BOTTOM)
    } else {
        let x = a.min.x.min(screen.max.x - CARD_W - 48.0).max(screen.min.x + 12.0);
        (Pos2::new(x, a.max.y + 18.0), Align2::LEFT_TOP)
    }
}

impl ArgusApp {
    fn enter_tour_step(&mut self, step: usize) {
        self.welcome.step = step.min(STEPS.len() - 1);
        self.eye.blink();
        // Passenden Tab zeigen, damit der Nutzer sieht, was erklärt wird
        self.active_tab = match self.welcome.step {
            3 => ActiveTab::Hardware,
            5 => ActiveTab::Wizard,
            6 => ActiveTab::AiEngine,
            8 => ActiveTab::Help,
            _ => ActiveTab::LiveViewport,
        };
    }

    fn finish_tour(&mut self) {
        self.welcome.active = false;
        self.welcome.anchors.clear();
        self.active_tab = ActiveTab::LiveViewport;
        self.cfg.welcome_done = true;
        self.save_config();
        // Ohne lokale Modelle direkt den Cloud-Tab öffnen (verbindet sich erst nach Klick)
        if !self.model_mgr.is_loaded() {
            self.active_tab = ActiveTab::Cloud;
        }
    }

    /// Startet die Tour erneut (Button im Hilfe-Tab).
    pub(in crate::ui) fn restart_welcome_tour(&mut self) {
        self.welcome.restart();
        self.enter_tour_step(0);
    }

    pub(in crate::ui) fn show_welcome_tour(&mut self, ctx: &egui::Context) {
        if !self.welcome.active {
            return;
        }
        let step_idx = self.welcome.step;
        let step = &STEPS[step_idx];
        let screen = ctx.content_rect();
        let time = ctx.input(|i| i.time) as f32;
        let highlight = self
            .welcome
            .current_anchor_rect()
            .map(|r| r.expand(5.0).intersect(screen));

        // 1) Abdunkeln mit Aussparung um das markierte Element
        let painter = ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("welcome_dim")));
        let dim = Color32::from_black_alpha(195);
        match highlight {
            Some(h) => {
                let rects = [
                    Rect::from_min_max(screen.min, Pos2::new(screen.max.x, h.min.y)),
                    Rect::from_min_max(Pos2::new(screen.min.x, h.max.y), screen.max),
                    Rect::from_min_max(Pos2::new(screen.min.x, h.min.y), Pos2::new(h.min.x, h.max.y)),
                    Rect::from_min_max(Pos2::new(h.max.x, h.min.y), Pos2::new(screen.max.x, h.max.y)),
                ];
                for r in rects {
                    if r.is_positive() {
                        painter.rect_filled(r, 0.0, dim);
                    }
                }
                // Pulsierender Rahmen + weicher äußerer Ring
                let pulse = 0.5 + 0.5 * (time * 3.2).sin();
                let a = (150.0 + 105.0 * pulse) as u8;
                painter.rect_stroke(
                    h,
                    6.0,
                    Stroke::new(2.5, Color32::from_rgba_unmultiplied(108, 182, 230, a)),
                    egui::StrokeKind::Outside,
                );
                let ring = h.expand(3.0 + 6.0 * pulse);
                painter.rect_stroke(
                    ring,
                    9.0,
                    Stroke::new(
                        1.5,
                        Color32::from_rgba_unmultiplied(108, 182, 230, (90.0 * (1.0 - pulse)) as u8),
                    ),
                    egui::StrokeKind::Outside,
                );
            }
            None => {
                painter.rect_filled(screen, 0.0, dim);
            }
        }
        ctx.request_repaint();

        // Das Auge bleibt über der Abdunkelung sichtbar, damit man seinem Blick folgen kann
        if let Some(eye_rect) = self.welcome.anchors.get(&TourAnchor::Eye).copied() {
            egui::Area::new(Id::unique("welcome_eye"))
                .order(Order::Tooltip)
                .fixed_pos(eye_rect.min)
                .interactable(false)
                .show(ctx, |ui| {
                    self.eye.paint_header_eye(ui, eye_rect.width());
                });
        }

        // 2) Erklär-Karte
        let (pos, pivot) = card_placement(highlight, screen);
        let lang = self.cfg.language;
        let auto_check = self.cfg.cloud.auto_check_updates;
        let detected = self.welcome.detected_lang;
        let total = STEPS.len();
        let mut action: Option<TourAction> = None;

        let area = egui::Area::new(Id::unique("welcome_card"))
            .order(Order::Tooltip)
            .fixed_pos(pos)
            .pivot(pivot)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .fill(CARD_BG)
                    .stroke(Stroke::new(1.5, ACCENT))
                    .corner_radius(10.0)
                    .inner_margin(16.0)
                    .show(ui, |ui| {
                        ui.set_width(CARD_W);

                        // Fortschritt als Punkte
                        ui.horizontal(|ui| {
                            for i in 0..total {
                                let (r, _) = ui.allocate_exact_size(Vec2::splat(9.0), egui::Sense::hover());
                                let col = if i == step_idx {
                                    ACCENT
                                } else if i < step_idx {
                                    Color32::from_rgb(70, 110, 140)
                                } else {
                                    Color32::from_rgb(45, 52, 64)
                                };
                                ui.painter().circle_filled(r.center(), 3.5, col);
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(
                                    egui::RichText::new(format!("{} / {}", step_idx + 1, total))
                                        .small()
                                        .color(Color32::from_rgb(140, 155, 175)),
                                );
                            });
                        });
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(t(step.title.0, step.title.1))
                                .size(19.0)
                                .strong()
                                .color(Color32::from_rgb(232, 242, 250)),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(t(step.body.0, step.body.1))
                                .size(14.0)
                                .color(Color32::from_rgb(196, 208, 222)),
                        );

                        match step.extra {
                            StepExtra::LanguagePicker => {
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    for l in [UiLanguage::En, UiLanguage::De] {
                                        let selected = lang == l;
                                        let txt = egui::RichText::new(l.display_name()).size(15.0);
                                        let btn = egui::Button::new(if selected {
                                            txt.strong().color(Color32::from_rgb(15, 22, 32))
                                        } else {
                                            txt
                                        })
                                        .fill(if selected { ACCENT } else { Color32::from_rgb(32, 40, 54) })
                                        .min_size(Vec2::new(120.0, 30.0));
                                        if ui.add(btn).clicked() && !selected {
                                            action = Some(TourAction::Language(l));
                                        }
                                    }
                                });
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{}: {}",
                                        t("Detected from your system", "Von deinem System erkannt"),
                                        detected.display_name()
                                    ))
                                    .small()
                                    .color(Color32::from_rgb(140, 155, 175)),
                                );
                            }
                            StepExtra::AutoCheckToggle => {
                                ui.add_space(8.0);
                                let mut v = auto_check;
                                if ui
                                    .checkbox(
                                        &mut v,
                                        t(
                                            "Check for new models automatically at startup",
                                            "Beim Start automatisch nach neuen Modellen suchen",
                                        ),
                                    )
                                    .changed()
                                {
                                    action = Some(TourAction::AutoCheck(v));
                                }
                                ui.label(
                                    egui::RichText::new(t(
                                        "Off by default. You can change this any time in the Cloud tab.",
                                        "Standardmäßig aus. Du kannst das jederzeit im Cloud-Tab ändern.",
                                    ))
                                    .small()
                                    .color(Color32::from_rgb(140, 155, 175)),
                                );
                            }
                            StepExtra::None | StepExtra::Finish => {}
                        }

                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            if step.extra != StepExtra::Finish
                                && ui
                                    .add(egui::Button::new(
                                        egui::RichText::new(t("Skip tour", "Tour überspringen"))
                                            .color(Color32::from_rgb(140, 155, 175)),
                                    ).frame(false))
                                    .clicked()
                            {
                                action = Some(TourAction::Skip);
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let (label, act) = if step.extra == StepExtra::Finish {
                                    (t("Let's go", "Los geht's"), TourAction::Finish)
                                } else {
                                    (t("Next  >", "Weiter  >"), TourAction::Next)
                                };
                                let primary = egui::Button::new(
                                    egui::RichText::new(label)
                                        .strong()
                                        .color(Color32::from_rgb(15, 22, 32)),
                                )
                                .fill(ACCENT)
                                .min_size(Vec2::new(96.0, 28.0));
                                if ui.add(primary).clicked() {
                                    action = Some(act);
                                }
                                if step_idx > 0
                                    && ui
                                        .add(egui::Button::new(t("<  Back", "<  Zurück")).min_size(Vec2::new(80.0, 28.0)))
                                        .clicked()
                                {
                                    action = Some(TourAction::Back);
                                }
                            });
                        });
                    });
            });
        self.welcome.card_rect = Some(area.response.rect);

        // Tastatur: Pfeiltasten blättern, Escape beendet (nur ohne fokussiertes Eingabefeld)
        if action.is_none() && ctx.memory(|m| m.focused().is_none()) {
            ctx.input(|i| {
                if i.key_pressed(egui::Key::ArrowRight) {
                    action = Some(if step_idx + 1 >= total { TourAction::Finish } else { TourAction::Next });
                } else if i.key_pressed(egui::Key::ArrowLeft) && step_idx > 0 {
                    action = Some(TourAction::Back);
                } else if i.key_pressed(egui::Key::Escape) {
                    action = Some(TourAction::Skip);
                }
            });
        }

        match action {
            Some(TourAction::Next) => self.enter_tour_step(step_idx + 1),
            Some(TourAction::Back) => self.enter_tour_step(step_idx.saturating_sub(1)),
            Some(TourAction::Skip | TourAction::Finish) => self.finish_tour(),
            Some(TourAction::Language(l)) => {
                self.apply_language(ctx, l);
                self.eye.blink();
            }
            Some(TourAction::AutoCheck(v)) => {
                self.cfg.cloud.auto_check_updates = v;
                self.save_config();
            }
            None => {}
        }
    }
}
