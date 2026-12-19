//! Live-Ansicht ohne Kamerabild: Checkliste "Was fehlt noch bis zum Guiding?" und daneben das
//! Argus-Auge in gedämpften Graustufen.

use crate::hardware::MountProtocol;
use crate::ui::i18n::t;
use crate::ui::{ActiveTab, ArgusApp};
use eframe::egui::{self, Color32, RichText};

/// Kantenlänge des gerasterten Logos (Pixel).
const LOGO_PX: u32 = 256;

const COL_OK: Color32 = Color32::from_rgb(120, 200, 140);
const COL_TODO: Color32 = Color32::from_rgb(235, 203, 139);
const COL_DIM: Color32 = Color32::from_rgb(128, 140, 160);

/// Ein Punkt der Checkliste.
struct Step {
    done: bool,
    title: &'static str,
    hint: String,
    /// Tab, den ein Klick auf den Punkt öffnet
    tab: Option<ActiveTab>,
}

/// Offenes Argus-Auge als Graustufen-Textur ohne dunkles App-Badge: Helligkeit bestimmt die
/// Deckkraft, das Badge (sehr dunkel) wird durchsichtig.
fn logo_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let rgba = crate::ui::eye_icon::render_open_eye_rgba(LOGO_PX);
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        let lum = 0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32;
        let x = ((lum - 40.0) / 60.0).clamp(0.0, 1.0);
        let cover = x * x * (3.0 - 2.0 * x);
        let gray = (55.0 + lum * 0.4).min(150.0) as u8;
        out.extend_from_slice(&[gray, gray, gray, (px[3] as f32 * cover) as u8]);
    }
    let img = egui::ColorImage::from_rgba_unmultiplied([LOGO_PX as usize; 2], &out);
    ctx.load_texture("argus_start_logo", img, egui::TextureOptions::LINEAR)
}

impl ArgusApp {
    fn start_steps(&self) -> Vec<Step> {
        let camera = self.cam_info.as_ref();
        let st4 = self.mount_protocol == MountProtocol::OnCameraSt4 && camera.is_some();
        vec![
            Step {
                done: self.model_mgr.is_loaded(),
                title: t("AI models", "KI-Modelle"),
                hint: if self.model_mgr.is_loaded() {
                    self.cfg.model.active_id.clone()
                } else {
                    t("Download them in the Cloud tab", "Im Cloud-Tab herunterladen").into()
                },
                tab: Some(ActiveTab::Cloud),
            },
            Step {
                done: camera.is_some(),
                title: t("Guide camera", "Guide-Kamera"),
                hint: match camera {
                    Some(c) => c.name.clone(),
                    None => t("Connect it in the Hardware tab", "Im Hardware-Tab verbinden").into(),
                },
                tab: Some(ActiveTab::Hardware),
            },
            Step {
                done: self.mount_state.connected || st4,
                title: t("Mount", "Montierung"),
                hint: if st4 {
                    t("ST-4 via the camera", "ST-4 über die Kamera").into()
                } else if self.mount_state.connected {
                    t("Connected", "Verbunden").into()
                } else {
                    t("Connect it in the Hardware tab", "Im Hardware-Tab verbinden").into()
                },
                tab: Some(ActiveTab::Hardware),
            },
            Step {
                done: self.looping,
                title: t("Camera loop", "Belichtungsschleife"),
                hint: if camera.is_some() {
                    t("Click 'Start Loop' in the sidebar", "In der Seitenleiste 'Loop starten' klicken").into()
                } else {
                    t("Available once the camera is connected", "Verfügbar, sobald die Kamera verbunden ist").into()
                },
                tab: None,
            },
            Step {
                done: self.calib_matrix.valid,
                title: t("Calibration", "Kalibrierung"),
                hint: if self.calib_matrix.valid {
                    t("Ready", "Bereit").into()
                } else {
                    t(
                        "Run the wizard, or Argus calibrates at the first guiding start",
                        "Assistent ausführen, sonst kalibriert Argus beim ersten Guiding-Start",
                    )
                    .into()
                },
                tab: Some(ActiveTab::Wizard),
            },
        ]
    }

    /// Ersetzt die leere Live-Ansicht, solange kein Kamerabild da ist.
    pub(in crate::ui) fn show_start_screen(&mut self, ui: &mut egui::Ui) {
        let logo = self.start_logo.get_or_insert_with(|| logo_texture(ui.ctx())).clone();
        let steps = self.start_steps();
        let avail = ui.available_size();
        let logo_size = (avail.y * 0.45).clamp(120.0, 260.0);
        let list_w = 340.0_f32.min(avail.x * 0.5);
        let total_w = list_w + 48.0 + logo_size;
        let content_h = logo_size.max(steps.len() as f32 * 46.0 + 40.0);

        ui.add_space(((avail.y - content_h) * 0.5).max(8.0));
        ui.horizontal(|ui| {
            ui.add_space(((avail.x - total_w) * 0.5).max(8.0));
            ui.vertical(|ui| {
                ui.set_width(list_w);
                ui.label(
                    RichText::new(t("Ready to guide?", "Bereit zum Guiden?"))
                        .size(18.0)
                        .strong()
                        .color(Color32::from_rgb(200, 212, 226)),
                );
                ui.add_space(8.0);
                for step in steps {
                    let (mark, col) = if step.done { ("✔", COL_OK) } else { ("✖", COL_TODO) };
                    let resp = ui
                        .horizontal(|ui| {
                            ui.label(RichText::new(mark).size(16.0).color(col));
                            ui.vertical(|ui| {
                                ui.label(RichText::new(step.title).size(14.0).strong());
                                ui.label(RichText::new(&step.hint).small().color(COL_DIM));
                            });
                        })
                        .response;
                    if let Some(tab) = step.tab {
                        let resp = resp.interact(egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            self.active_tab = tab;
                        }
                    }
                    ui.add_space(6.0);
                }
            });
            ui.add_space(48.0);
            ui.add(egui::Image::new(&logo).fit_to_exact_size(egui::vec2(logo_size, logo_size)));
        });
    }
}
