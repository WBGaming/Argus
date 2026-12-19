//! Schwebende Fenster und Dialoge.

mod app_update;
mod cal_slew;
mod crash_report;
mod dark_dialogs;
mod training;
mod uncalibrated;
mod welcome;

pub(in crate::ui) use crash_report::CrashDialog;
pub(in crate::ui) use welcome::{TourAnchor, WelcomeTour};
