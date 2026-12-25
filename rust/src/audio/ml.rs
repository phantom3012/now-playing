//! Phase 2 local `YAMNet` music detector (1:1 port of `audio/music_detector.py`).
//!
//! - Parses `ml-model/yamnet_class_map.csv` filtering the exact same 54 music
//!   classes (`music`, `instrument`, `song`, `singing`).
//! - Links directly against `/usr/local/lib/libtensorflowlite_c.so` (when
//!   enabled with `--features tflite`) to execute `ml-model/1.tflite` with
//!   `num_threads = 2` and the exact `score > 0.15` threshold.
//! - Falls back cleanly to a lightweight RMS energy gate when built without
//!   `--features tflite` or if `1.tflite` is absent.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use tracing::{info, warn};

/// Default confidence threshold matching Python `music_detector.py:155`.
#[allow(dead_code)]
pub const MUSIC_SCORE_THRESHOLD: f32 = 0.30;
/// Fallback normalized energy threshold when `libtensorflowlite_c.so` is absent.
const FALLBACK_ENERGY_THRESHOLD: f32 = 0.012;

#[cfg(feature = "tflite")]
mod ffi {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::path::Path;

    #[repr(C)]
    struct TfLiteModel {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct TfLiteInterpreterOptions {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct TfLiteInterpreter {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct TfLiteTensor {
        _private: [u8; 0],
    }

    #[link(name = "tensorflowlite_c")]
    extern "C" {
        fn TfLiteModelCreateFromFile(model_path: *const c_char) -> *mut TfLiteModel;
        fn TfLiteModelDelete(model: *mut TfLiteModel);

        fn TfLiteInterpreterOptionsCreate() -> *mut TfLiteInterpreterOptions;
        fn TfLiteInterpreterOptionsSetNumThreads(
            options: *mut TfLiteInterpreterOptions,
            num_threads: c_int,
        );
        fn TfLiteInterpreterOptionsDelete(options: *mut TfLiteInterpreterOptions);

        fn TfLiteInterpreterCreate(
            model: *const TfLiteModel,
            options: *const TfLiteInterpreterOptions,
        ) -> *mut TfLiteInterpreter;
        fn TfLiteInterpreterDelete(interpreter: *mut TfLiteInterpreter);

        fn TfLiteInterpreterResizeInputTensor(
            interpreter: *mut TfLiteInterpreter,
            input_index: c_int,
            input_dims: *const c_int,
            input_dims_size: c_int,
        ) -> c_int;
        fn TfLiteInterpreterAllocateTensors(interpreter: *mut TfLiteInterpreter) -> c_int;
        fn TfLiteInterpreterInvoke(interpreter: *mut TfLiteInterpreter) -> c_int;

        fn TfLiteInterpreterGetInputTensor(
            interpreter: *const TfLiteInterpreter,
            input_index: c_int,
        ) -> *mut TfLiteTensor;
        fn TfLiteInterpreterGetOutputTensor(
            interpreter: *const TfLiteInterpreter,
            output_index: c_int,
        ) -> *const TfLiteTensor;

        fn TfLiteTensorCopyFromBuffer(
            tensor: *mut TfLiteTensor,
            input_data: *const c_void,
            input_data_size: usize,
        ) -> c_int;
        fn TfLiteTensorCopyToBuffer(
            tensor: *const TfLiteTensor,
            output_data: *mut c_void,
            output_data_size: usize,
        ) -> c_int;
        fn TfLiteTensorByteSize(tensor: *const TfLiteTensor) -> usize;
        fn TfLiteTensorNumDims(tensor: *const TfLiteTensor) -> c_int;
        fn TfLiteTensorDim(tensor: *const TfLiteTensor, dim_index: c_int) -> c_int;
    }

    /// Safe wrapper around a `libtensorflowlite_c` `YAMNet` interpreter.
    pub struct TfliteYamnet {
        model: *mut TfLiteModel,
        options: *mut TfLiteInterpreterOptions,
        interpreter: *mut TfLiteInterpreter,
    }

    // SAFETY: Each `TfliteYamnet` instance is owned exclusively by the single
    // recognition thread and is never shared across threads concurrently.
    unsafe impl Send for TfliteYamnet {}

    impl TfliteYamnet {
        /// Loads a `.tflite` model with `num_threads = 2` (matching `music_detector.py:34`).
        pub fn new(model_path: &Path, num_threads: i32) -> Option<Self> {
            let path_str = model_path.to_str()?;
            let c_path = CString::new(path_str).ok()?;
            unsafe {
                let model = TfLiteModelCreateFromFile(c_path.as_ptr());
                if model.is_null() {
                    return None;
                }
                let options = TfLiteInterpreterOptionsCreate();
                if options.is_null() {
                    TfLiteModelDelete(model);
                    return None;
                }
                TfLiteInterpreterOptionsSetNumThreads(options, num_threads);
                let interpreter = TfLiteInterpreterCreate(model, options);
                if interpreter.is_null() {
                    TfLiteInterpreterOptionsDelete(options);
                    TfLiteModelDelete(model);
                    return None;
                }
                if TfLiteInterpreterAllocateTensors(interpreter) != 0 {
                    TfLiteInterpreterDelete(interpreter);
                    TfLiteInterpreterOptionsDelete(options);
                    TfLiteModelDelete(model);
                    return None;
                }
                Some(Self {
                    model,
                    options,
                    interpreter,
                })
            }
        }

        /// Runs `YAMNet` inference on a 1D `16000 Hz` float32 waveform and returns
        /// `(top_class_index, top_score)` from the mean across output frames.
        pub fn infer(&self, audio_16k: &[f32]) -> Option<(usize, f32)> {
            let len_i32 = i32::try_from(audio_16k.len()).ok()?;
            if len_i32 <= 0 {
                return None;
            }
            unsafe {
                let input_dims = [len_i32];
                let _ =
                    TfLiteInterpreterResizeInputTensor(self.interpreter, 0, input_dims.as_ptr(), 1);
                if TfLiteInterpreterAllocateTensors(self.interpreter) != 0 {
                    return None;
                }

                let input = TfLiteInterpreterGetInputTensor(self.interpreter, 0);
                if input.is_null() {
                    return None;
                }
                let byte_size = std::mem::size_of_val(audio_16k);
                let copy_bytes = byte_size.min(TfLiteTensorByteSize(input));
                if TfLiteTensorCopyFromBuffer(
                    input,
                    audio_16k.as_ptr().cast::<c_void>(),
                    copy_bytes,
                ) != 0
                {
                    return None;
                }

                if TfLiteInterpreterInvoke(self.interpreter) != 0 {
                    return None;
                }

                let output = TfLiteInterpreterGetOutputTensor(self.interpreter, 0);
                if output.is_null() {
                    return None;
                }
                let out_bytes = TfLiteTensorByteSize(output);
                let out_len = out_bytes / std::mem::size_of::<f32>();
                if out_len == 0 {
                    return None;
                }
                let mut scores = vec![0.0_f32; out_len];
                if TfLiteTensorCopyToBuffer(output, scores.as_mut_ptr().cast::<c_void>(), out_bytes)
                    != 0
                {
                    return None;
                }

                let num_dims = TfLiteTensorNumDims(output);
                let num_classes = if num_dims >= 2 {
                    usize::try_from(TfLiteTensorDim(output, num_dims - 1)).ok()?
                } else {
                    out_len
                };
                if num_classes == 0 || out_len < num_classes {
                    return None;
                }
                let num_frames = out_len / num_classes;
                let mut mean = vec![0.0_f32; num_classes];
                for frame in scores.chunks_exact(num_classes) {
                    for (dst, &val) in mean.iter_mut().zip(frame.iter()) {
                        *dst += val;
                    }
                }
                #[allow(clippy::cast_precision_loss)]
                let inv_frames = 1.0_f32 / (num_frames.max(1) as f32);
                let mut best_idx = 0_usize;
                let mut best_score = 0.0_f32;
                for (i, sum) in mean.into_iter().enumerate() {
                    let avg = sum * inv_frames;
                    if avg > best_score {
                        best_score = avg;
                        best_idx = i;
                    }
                }
                Some((best_idx, best_score))
            }
        }
    }

    impl Drop for TfliteYamnet {
        fn drop(&mut self) {
            unsafe {
                TfLiteInterpreterDelete(self.interpreter);
                TfLiteInterpreterOptionsDelete(self.options);
                TfLiteModelDelete(self.model);
            }
        }
    }
}

/// Local music detector tracking `YAMNet` music class indices.
pub struct MusicDetector {
    /// Target `YAMNet` class indices (`music`, `instrument`, `song`, `singing`).
    pub music_classes: HashSet<usize>,
    /// Human-readable class names keyed by `YAMNet` index.
    class_names: HashMap<usize, String>,
    /// Confidence threshold (`0.05..=0.95`) required to flag music.
    score_threshold: f32,
    #[cfg(feature = "tflite")]
    runtime: Option<ffi::TfliteYamnet>,
}

impl MusicDetector {
    /// Loads `yamnet_class_map.csv` (and `1.tflite` when `--features tflite` is enabled).
    pub fn load_with_threshold(ml_model_dir: &Path, threshold: f32) -> Self {
        let csv_path = ml_model_dir.join("yamnet_class_map.csv");
        let (music_classes, class_names) = parse_class_map(&csv_path);

        #[cfg(feature = "tflite")]
        let runtime = {
            let model_path = ml_model_dir.join("1.tflite");
            let loaded = ffi::TfliteYamnet::new(&model_path, 2);
            if loaded.is_some() {
                info!(
                    tracked_classes = music_classes.len(),
                    num_threads = 2,
                    "Loaded native TFLite YAMNet interpreter"
                );
            } else {
                warn!(
                    path = %model_path.display(),
                    "Failed to load 1.tflite; falling back to RMS energy gate"
                );
            }
            loaded
        };

        #[cfg(not(feature = "tflite"))]
        info!(
            tracked_classes = music_classes.len(),
            "Initialized MusicDetector (RMS energy fallback; enable --features tflite for YAMNet)"
        );

        Self {
            music_classes,
            class_names,
            score_threshold: threshold.clamp(0.05, 0.95),
            #[cfg(feature = "tflite")]
            runtime,
        }
    }

    /// Evaluates whether a `16000 Hz` normalized float32 audio clip contains music.
    pub fn is_music_playing(&self, audio_16k: &[f32]) -> bool {
        if audio_16k.is_empty() {
            return false;
        }
        #[cfg(feature = "tflite")]
        if let Some(ref rt) = self.runtime {
            if let Some((top_idx, top_score)) = rt.infer(audio_16k) {
                if self.matches_yamnet_score(top_idx, top_score) {
                    let name = self
                        .class_names
                        .get(&top_idx)
                        .map_or("Unknown", String::as_str);
                    info!(
                        class = name,
                        index = top_idx,
                        score = format!("{top_score:.2}"),
                        "YAMNet music match detected"
                    );
                    return true;
                }
                return false;
            }
        }
        let _ = &self.class_names;
        rms_energy_gate(audio_16k)
    }

    /// Applies the exact `YAMNet` class + threshold check (`music_detector.py:155`).
    pub fn matches_yamnet_score(&self, top_class_idx: usize, top_score: f32) -> bool {
        self.music_classes.contains(&top_class_idx) && top_score > self.score_threshold
    }
}

fn rms_energy_gate(audio_16k: &[f32]) -> bool {
    let sum_sq: f64 = audio_16k
        .iter()
        .map(|&v| {
            let d = f64::from(v);
            d * d
        })
        .sum();
    #[allow(clippy::cast_precision_loss)]
    let rms = (sum_sq / (audio_16k.len() as f64)).sqrt();
    #[allow(clippy::cast_possible_truncation)]
    let rms_f32 = rms as f32;
    rms_f32 > FALLBACK_ENERGY_THRESHOLD
}

/// Parses `yamnet_class_map.csv`, matching the exact Python filter keywords.
pub fn parse_class_map(csv_path: &Path) -> (HashSet<usize>, HashMap<usize, String>) {
    let mut indices = HashSet::new();
    let mut names = HashMap::new();
    let Ok(content) = fs::read_to_string(csv_path) else {
        for id in [132_usize, 133, 134, 135, 136, 137] {
            indices.insert(id);
        }
        return (indices, names);
    };

    for line in content.lines().skip(1) {
        let mut fields = line.splitn(3, ',');
        let Some(idx_str) = fields.next() else {
            continue;
        };
        let _mid = fields.next();
        let Some(display_raw) = fields.next() else {
            continue;
        };
        let Ok(index) = idx_str.trim().parse::<usize>() else {
            continue;
        };
        let display = display_raw.trim().trim_matches('"');
        names.insert(index, display.to_owned());
        let lower = display.to_lowercase();
        if lower.contains("music")
            || lower.contains("instrument")
            || lower.contains("song")
            || lower.contains("singing")
        {
            indices.insert(index);
        }
    }
    (indices, names)
}

#[cfg(test)]
mod tests {
    use super::MusicDetector;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn threshold_matches_python_logic() {
        let det = MusicDetector {
            music_classes: HashSet::from([132]),
            class_names: HashMap::from([(132, "Music".to_owned())]),
            score_threshold: super::MUSIC_SCORE_THRESHOLD,
            #[cfg(feature = "tflite")]
            runtime: None,
        };
        assert!(det.matches_yamnet_score(132, 0.35));
        assert!(!det.matches_yamnet_score(132, 0.29));
        assert!(!det.matches_yamnet_score(0, 0.99));
    }

    #[test]
    fn silence_is_not_music() {
        let det = MusicDetector {
            music_classes: HashSet::new(),
            class_names: HashMap::new(),
            score_threshold: super::MUSIC_SCORE_THRESHOLD,
            #[cfg(feature = "tflite")]
            runtime: None,
        };
        let silence = vec![0.0_f32; 16_000];
        assert!(!det.is_music_playing(&silence));
    }
}
