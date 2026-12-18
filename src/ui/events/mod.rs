//! Verarbeitung der Hintergrund-Worker-Ereignisse (Kamera, Montierung, Rotator, Discovery, N.I.N.A., Cloud).

mod camera;
mod cloud;
mod discovery;
mod mount;
mod nina;
mod dark_scan;
mod frame_overlays;
pub(in crate::ui) mod guiding_step;
mod quick_cal;
