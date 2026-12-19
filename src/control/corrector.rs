use anyhow::{Context, Result, anyhow};
use ndarray::Array3;
use ort::environment::Environment;
use ort::session::{Session, builder::GraphOptimizationLevel};
use ort::value::TensorRef;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::Path;

pub const CORRECTOR_SEQ_LEN: usize = 16;
pub const CORRECTOR_FEATURES: usize = 12;

/// Bekannte Corrector-Generationen, neueste zuerst: (Modell-ID, Anzeigename).
pub const CORRECTOR_VARIANTS: &[(&str, &str)] = &[
    ("corrector_v3", "Corrector V3"),
    ("corrector_v2", "Corrector V2 (Legacy)"),
    ("corrector_v1", "Corrector V1 (Legacy)"),
];

fn variant_path(id: &str) -> std::path::PathBuf {
    Path::new("models").join(format!("{id}.onnx"))
}

/// Installierte Corrector-Generationen (`.onnx` oder `.argusm`), neueste zuerst.
pub fn installed_corrector_variants() -> Vec<(&'static str, &'static str)> {
    CORRECTOR_VARIANTS
        .iter()
        .copied()
        .filter(|(id, _)| crate::cloud::resolve_model_file(&variant_path(id)).is_some())
        .collect()
}

/// Auswahl im Argus-Client zwischen klassischem Kalman-Filter und Stage-3-KI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemporalMode {
    #[default]
    ClassicKalman,
    NeuralCorrector,
}

#[derive(Debug, Clone, Copy)]
pub struct CorrectorInput {
    pub meas_ra: f64,
    pub meas_dec: f64,
    pub sigma_ra: f64,
    pub sigma_dec: f64,
    pub prev_pulse_ra: f64,
    pub prev_pulse_dec: f64,
    pub ppec_ff_ra: f64,
    pub dt_s: f64,
    pub used_ratio: f64,
    pub ppec_active: bool,
}

pub struct NeuralCorrector {
    session: Option<Session>,
    history: VecDeque<[f32; CORRECTOR_FEATURES]>,
    prev_meas_ra: f64,
    prev_meas_dec: f64,
    pub max_correction_as: f64,
    pub last_delta_ra: f64,
    pub last_delta_dec: f64,
    /// Modell-ID der geladenen Generation (z. B. "corrector_v3").
    pub loaded_id: Option<String>,
}

impl NeuralCorrector {
    pub fn new() -> Self {
        Self {
            session: None,
            history: VecDeque::with_capacity(CORRECTOR_SEQ_LEN),
            prev_meas_ra: 0.0,
            prev_meas_dec: 0.0,
            max_correction_as: 1.2, // Sicherheits-Clamp gegen Aufschaukeln
            last_delta_ra: 0.0,
            last_delta_dec: 0.0,
            loaded_id: None,
        }
    }

    /// Lädt eine bestimmte Generation (`variant` = ID aus [`CORRECTOR_VARIANTS`]).
    /// Leer, nicht installiert oder defekt: automatisch die neueste ladbare.
    pub fn load_variant(&mut self, env: &Environment, variant: &str) -> Result<()> {
        if CORRECTOR_VARIANTS.iter().any(|(id, _)| *id == variant)
            && self.load(env, variant_path(variant)).is_ok()
        {
            return Ok(());
        }
        let mut last_err = anyhow!("{}", crate::ui::i18n::t("No Stage 3 corrector found in models/", "Kein Stage-3-Corrector in models/ gefunden"));
        for (id, _) in CORRECTOR_VARIANTS {
            match self.load(env, variant_path(id)) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    /// Anzeigename der geladenen Generation (z. B. "Corrector V3").
    pub fn loaded_variant_name(&self) -> Option<&'static str> {
        let id = self.loaded_id.as_deref()?;
        CORRECTOR_VARIANTS
            .iter()
            .find(|(v, _)| *v == id)
            .map(|(_, name)| *name)
    }

    pub fn load(&mut self, env: &Environment, onnx_path: impl AsRef<Path>) -> Result<()> {
        let _mem = crate::memstat::Measure::set(crate::memstat::Meter::CorrectorLoad);
        crate::memstat::reset_meter(crate::memstat::Meter::CorrectorInfer);
        let (actual_path, model_bytes) = crate::cloud::load_model_bytes(onnx_path.as_ref())?;
        let session = Session::builder(env)?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| anyhow!("{e}"))?
            .with_intra_threads(1)
            .map_err(|e| anyhow!("{e}"))?
            .commit_from_memory(&model_bytes)
            .with_context(|| crate::ui::i18n::l10n!("Error loading {}", "Fehler beim Laden von {}", actual_path.display()))?;

        self.session = Some(session);
        self.loaded_id = actual_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string);
        self.reset();
        Ok(())
    }

    pub fn is_loaded(&self) -> bool {
        self.session.is_some()
    }

    pub fn reset(&mut self) {
        self.history.clear();
        self.prev_meas_ra = 0.0;
        self.prev_meas_dec = 0.0;
        self.last_delta_ra = 0.0;
        self.last_delta_dec = 0.0;
    }

    /// Schiebt den aktuellen Frame in den Ringpuffer und gibt `(korrigiertes_ra, korrigiertes_dec)` zurück.
    /// Solange weniger als 16 Frames vorliegen oder kein Modell geladen ist, werden die Rohwerte durchgereicht.
    pub fn correct(&mut self, inp: CorrectorInput) -> (f64, f64) {
        let _mem = crate::memstat::Measure::add(crate::memstat::Meter::CorrectorInfer);
        let d_ra = inp.meas_ra - self.prev_meas_ra;
        let d_dec = inp.meas_dec - self.prev_meas_dec;
        self.prev_meas_ra = inp.meas_ra;
        self.prev_meas_dec = inp.meas_dec;

        let feat: [f32; CORRECTOR_FEATURES] = [
            inp.meas_ra as f32,
            inp.meas_dec as f32,
            inp.sigma_ra as f32,
            inp.sigma_dec as f32,
            inp.prev_pulse_ra as f32,
            inp.prev_pulse_dec as f32,
            inp.ppec_ff_ra as f32,
            inp.dt_s as f32,
            inp.used_ratio as f32,
            d_ra as f32,
            d_dec as f32,
            if inp.ppec_active { 1.0 } else { 0.0 },
        ];

        if self.history.len() == CORRECTOR_SEQ_LEN {
            self.history.pop_front();
        }
        self.history.push_back(feat);

        if self.history.len() < CORRECTOR_SEQ_LEN {
            self.last_delta_ra = 0.0;
            self.last_delta_dec = 0.0;
            return (inp.meas_ra, inp.meas_dec);
        }

        let Some(session) = self.session.as_mut() else {
            return (inp.meas_ra, inp.meas_dec);
        };

        let mut arr = Array3::<f32>::zeros((1, CORRECTOR_SEQ_LEN, CORRECTOR_FEATURES));
        for (t, row) in self.history.iter().enumerate() {
            for f in 0..CORRECTOR_FEATURES {
                arr[[0, t, f]] = row[f];
            }
        }

        let Ok(outputs) = session.run(ort::inputs![
            "seq" => TensorRef::from_array_view(&arr).unwrap()
        ]) else {
            return (inp.meas_ra, inp.meas_dec);
        };

        if let Ok((_, data)) = outputs[0].try_extract_tensor::<f32>() {
            if data.len() >= 2 && data[0].is_finite() && data[1].is_finite() {
                let lim = self.max_correction_as;
                let cra = (data[0] as f64).clamp(-lim, lim);
                let cdec = (data[1] as f64).clamp(-lim, lim);
                self.last_delta_ra = cra;
                self.last_delta_dec = cdec;
                return (inp.meas_ra + cra, inp.meas_dec + cdec);
            }
        }

        (inp.meas_ra, inp.meas_dec)
    }
}