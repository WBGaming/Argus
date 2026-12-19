//! Nicht-grafische Hilfsmethoden von `ArgusApp` (Hardware, Guiding, Modelle).

mod cal_slew;
mod darks;
mod guiding;
mod hardware;
mod models;
mod reconnect;
mod mount_profile;
mod profiles;
mod training;

pub(in crate::ui) use darks::{DarkDecision, DarkPrompt, dark_choice_label};
pub(in crate::ui) use training::FramePrep;
pub(in crate::ui) use reconnect::AutoReconnect;
pub(in crate::ui) use cal_slew::{CalSlew, CalSlewPhase};

pub(in crate::ui) use models::{best_available_model_id, has_newer_successor, resolve_model_id};
