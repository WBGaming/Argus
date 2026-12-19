//! Inhalte der Haupt-Tabs im zentralen Bereich.

mod ai_engine;
mod assistant;
pub(in crate::ui) mod calibration;
mod cal_mini_view;
mod hardware;
mod cloud;
mod help;
mod live_view;
mod performance;
mod polar_align;
mod pulse_log;
mod settings;
mod start_screen;

pub(in crate::ui) use cal_mini_view::CalViewSnapshot;
pub(in crate::ui) use polar_align::PolarRun;
