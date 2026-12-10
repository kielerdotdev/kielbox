//! ONNX Runtime inference for the PP-OCR pipeline.
//!
//! The runtime library is loaded with `ort`'s `load-dynamic` from the absolute path in
//! an [`Install`]. No `ort` API is touched before that load succeeds, because `ort`
//! would otherwise fall back to loading `onnxruntime` by bare name. Loading happens on
//! the first [`shared`] call, which callers make from a worker thread.

use crate::{
    OcrError, OcrLine, OcrResult, Rgba,
    det::{self, DetConfig},
    dict::Dictionary,
    install::{self, Install},
    order,
    rec::{self, RecConfig},
};
use ort::{session::Session, value::Tensor};
use std::{
    fmt::Display,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

/// Model metadata key under which RapidOCR-style exports embed the dictionary.
const CHARACTER_METADATA: &str = "character";

pub struct Engine {
    det: Mutex<Session>,
    rec: Mutex<Session>,
    /// Dictionary as loaded; fitted to the model's class count in `fitted`.
    dict: Dictionary,
    fitted: OnceLock<Dictionary>,
    det_cfg: DetConfig,
    rec_cfg: RecConfig,
    install: Install,
    runtime_version: String,
    // Sessions hold their own reference to the environment; this keeps it named and
    // alive for the engine's lifetime.
    _env: ort::environment::Environment,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("install", &self.install)
            .field("runtime_version", &self.runtime_version)
            .field("rec_height", &self.rec_cfg.height)
            .finish_non_exhaustive()
    }
}

fn runtime_error(e: impl Display) -> OcrError {
    OcrError::Runtime(e.to_string())
}

fn model_error(path: &Path, e: impl Display) -> OcrError {
    OcrError::Model(format!("{}: {e}", path.display()))
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_else(|| "ONNX Runtime panicked".into())
}

static SHARED: Mutex<Option<Arc<Engine>>> = Mutex::new(None);

/// The process-wide engine, loaded on first use from the default folders. Only a
/// successful load is cached, so installing the models later works without a restart.
/// Call from a worker thread: the first call loads the runtime and both models.
pub fn shared() -> Result<Arc<Engine>, OcrError> {
    let mut slot = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(engine) = &*slot {
        return Ok(engine.clone());
    }
    let install = install::locate(&install::default_dirs(), install::exe_dir().as_deref())?;
    let engine = Arc::new(Engine::load(&install)?);
    tracing::info!(?engine, "offline OCR engine loaded");
    *slot = Some(engine.clone());
    Ok(engine)
}

/// Whether the engine is installed, without loading anything.
pub fn status() -> Result<Install, OcrError> {
    install::locate(&install::default_dirs(), install::exe_dir().as_deref())
}

impl Engine {
    /// Loads the runtime library and both models. Panics inside `ort` (for example an
    /// incompatible runtime) are reported as [`OcrError::Runtime`].
    pub fn load(install: &Install) -> Result<Self, OcrError> {
        catch_unwind(AssertUnwindSafe(|| Self::load_inner(install)))
            .unwrap_or_else(|p| Err(OcrError::Runtime(panic_text(&*p))))
    }

    fn load_inner(install: &Install) -> Result<Self, OcrError> {
        if !install.runtime.is_absolute() {
            return Err(OcrError::Runtime(format!(
                "refusing to load {} by relative path",
                install.runtime.display()
            )));
        }
        let env = ort::init_from(&install.runtime)
            .map_err(runtime_error)?
            .with_name("kielbox-ocr")
            .with_telemetry(false)
            .build()
            .map_err(runtime_error)?;
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
        let session = |path: &Path| -> Result<Session, OcrError> {
            Session::builder(&env)
                .map_err(runtime_error)?
                .with_intra_threads(threads)
                .map_err(runtime_error)?
                .commit_from_file(path)
                .map_err(|e| model_error(path, e))
        };
        let det = session(&install.det)?;
        let rec = session(&install.rec)?;
        let dim = |s: &Session, input: bool, axis: Option<usize>| -> Option<usize> {
            let outlets = if input { s.inputs() } else { s.outputs() };
            let shape = outlets.first()?.dtype().tensor_shape()?;
            let v = match axis {
                Some(a) => *shape.get(a)?,
                None => *shape.last()?,
            };
            usize::try_from(v).ok().filter(|&v| v > 0)
        };
        let rec_cfg = RecConfig {
            height: dim(&rec, true, Some(2)).unwrap_or(48),
            ..RecConfig::default()
        };
        if !(16..=128).contains(&rec_cfg.height) {
            return Err(model_error(
                &install.rec,
                format!("unexpected input height {}", rec_cfg.height),
            ));
        }
        let dict = if let Some(p) = &install.dict {
            Dictionary::load(p)?
        } else {
            let text = rec
                .metadata()
                .ok()
                .and_then(|m| m.custom(CHARACTER_METADATA))
                .ok_or_else(|| {
                    OcrError::NotInstalled(format!(
                        "{} missing in {} and the recognition model embeds no dictionary",
                        install::DICTIONARY,
                        install.dir.display()
                    ))
                })?;
            Dictionary::parse(&text)?
        };
        let fitted = OnceLock::new();
        if let Some(classes) = dim(&rec, false, None) {
            let _ = fitted.set(dict.clone().for_classes(classes)?);
        }
        // The library is loaded now, so this cannot fall back to a bare-name load.
        let runtime_version = ort::info()
            .split(',')
            .find_map(|p| p.trim().strip_prefix("git-branch="))
            .unwrap_or("unknown")
            .to_owned();
        Ok(Self {
            det: Mutex::new(det),
            rec: Mutex::new(rec),
            dict,
            fitted,
            det_cfg: DetConfig::default(),
            rec_cfg,
            install: install.clone(),
            runtime_version,
            _env: env,
        })
    }

    pub fn install(&self) -> &Install {
        &self.install
    }

    /// Detects and recognises text. `stop` is polled between boxes.
    pub fn recognize(&self, img: Rgba<'_>, stop: &dyn Fn() -> bool) -> Result<OcrResult, OcrError> {
        catch_unwind(AssertUnwindSafe(|| self.recognize_inner(img, stop)))
            .unwrap_or_else(|p| Err(OcrError::Runtime(panic_text(&*p))))
    }

    fn recognize_inner(
        &self,
        img: Rgba<'_>,
        stop: &dyn Fn() -> bool,
    ) -> Result<OcrResult, OcrError> {
        let input = det::preprocess(&img, &self.det_cfg);
        let boxes = {
            let mut session = self.det.lock().unwrap_or_else(PoisonError::into_inner);
            let (w, h) = (input.width, input.height);
            let tensor = Tensor::from_array((input.shape(), input.data)).map_err(runtime_error)?;
            let outputs = session
                .run(ort::inputs![tensor])
                .map_err(|e| model_error(&self.install.det, e))?;
            let (shape, prob) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| model_error(&self.install.det, e))?;
            let dims: &[i64] = shape;
            if dims.len() < 2
                || dims[dims.len() - 2..]
                    != [
                        i64::try_from(h).unwrap_or(-1),
                        i64::try_from(w).unwrap_or(-1),
                    ]
            {
                return Err(model_error(
                    &self.install.det,
                    format!("output shape {dims:?} for a {w} × {h} input"),
                ));
            }
            det::postprocess(&prob[..w * h], w, h, img.width, img.height, &self.det_cfg)
        };
        let mut lines = vec![];
        for b in boxes {
            if stop() {
                return Err(OcrError::Cancelled);
            }
            let Some(input) = rec::preprocess(&img, &b.quad, &self.rec_cfg) else {
                continue;
            };
            let mut session = self.rec.lock().unwrap_or_else(PoisonError::into_inner);
            let tensor = Tensor::from_array((input.shape(), input.data)).map_err(runtime_error)?;
            let outputs = session
                .run(ort::inputs![tensor])
                .map_err(|e| model_error(&self.install.rec, e))?;
            let (shape, probs) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| model_error(&self.install.rec, e))?;
            let dims: &[i64] = shape;
            let classes = dims
                .last()
                .and_then(|&c| usize::try_from(c).ok())
                .filter(|&c| c > 0 && dims.len() == 3)
                .ok_or_else(|| model_error(&self.install.rec, format!("output shape {dims:?}")))?;
            let dict = if let Some(d) = self.fitted.get() {
                d
            } else {
                let d = self.dict.clone().for_classes(classes)?;
                self.fitted.get_or_init(|| d)
            };
            let (text, score) = rec::ctc_decode(probs, classes, dict);
            if score < self.rec_cfg.min_score || text.trim().is_empty() {
                continue;
            }
            lines.push(OcrLine {
                text: text.trim().to_owned(),
                bbox: b.quad,
                confidence: Some(score),
                row: 0,
            });
        }
        Ok(OcrResult {
            lines: order::sort_lines(lines),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_runtime_library_is_a_clear_error_not_a_panic() {
        let dir = std::env::temp_dir().join(format!("kielbox-ocr-engine-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A file that exists but is not a library.
        let runtime = dir.join(install::runtime_names()[0]);
        std::fs::write(&runtime, b"not a library").unwrap();
        let install = Install {
            dir: dir.clone(),
            det: dir.join(install::DET_MODEL),
            rec: dir.join(install::REC_MODEL),
            dict: None,
            runtime,
        };
        let err = Engine::load(&install).unwrap_err();
        assert!(matches!(err, OcrError::Runtime(_)), "{err}");
        assert!(err.to_string().contains("could not be loaded"), "{err}");

        let relative = Install {
            runtime: install::runtime_names()[0].into(),
            ..install
        };
        let err = Engine::load(&relative).unwrap_err().to_string();
        assert!(err.contains("relative path"), "{err}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
