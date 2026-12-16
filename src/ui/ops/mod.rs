//! Nicht-grafische Hilfsmethoden von `ArgusApp` (Hardware, Guiding, Modelle).

mod guiding;
mod hardware;
mod models;

pub(in crate::ui) use models::{best_available_model_id, has_newer_successor, resolve_model_id};
