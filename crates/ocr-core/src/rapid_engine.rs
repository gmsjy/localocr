use std::path::Path;

use rapidocr_core::config::{
    DetInputLimits, DetOverflowBehavior, ExecutionProvider, InferenceOptions, PipelineConfig,
};
use rapidocr_core::model::{
    DEFAULT_MODEL_SET_NAME, ModelCache, ModelDownloadMode, model_set_by_name,
};
use rapidocr_core::{OcrCancellationToken, OcrRuntime, RapidOcr};

use crate::{OcrError, TextExecutionProvider, TextRegion};

pub(crate) struct RapidTextEngine {
    ocr: RapidOcr,
    current_limits: (u32, u64),
    adaptive_limits: bool,
}

impl RapidTextEngine {
    pub(crate) fn load(
        models_dir: &Path,
        runtime: &OcrRuntime,
        text_threads: usize,
        execution_provider: TextExecutionProvider,
        det_max_side: u32,
        det_max_pixels: u64,
        adaptive_limits: bool,
    ) -> Result<Self, OcrError> {
        let cache = ModelCache::new(models_dir);
        let model_set = model_set_by_name(DEFAULT_MODEL_SET_NAME)
            .expect("rapidocr-core default model set must exist");
        let pipeline = PipelineConfig::without_cls();

        let missing = cache.missing_assets_for_pipeline(model_set, pipeline);
        if !missing.is_empty() {
            let names = missing
                .iter()
                .map(|asset| asset.filename)
                .collect::<Vec<_>>()
                .join("、");
            return Err(OcrError::ModelMissing(format!(
                "缺少 PP-OCRv6 Small 文字模型文件：{names}。请打开模型中心下载安装；识别过程中不会自动联网。"
            )));
        }
        cache
            .ensure_model_set_for_pipeline(model_set, pipeline, ModelDownloadMode::Never)
            .map_err(|error| {
                OcrError::ModelMissing(format!(
                    "PP-OCRv6 Small 文字模型不可用：{error}。请在模型中心重新下载并校验。"
                ))
            })?;
        let mut inference = InferenceOptions::new().with_intra_threads(text_threads.max(1));
        if execution_provider == TextExecutionProvider::DirectMl {
            inference = inference.with_execution_provider(ExecutionProvider::DirectMl);
        }
        let mut config = cache
            .config_for(model_set)
            .with_pipeline(pipeline)
            .with_inference_options(inference);
        if let Some(detector) = config.det.as_mut() {
            detector.input_limits = DetInputLimits::new(
                Some(det_max_side),
                Some(det_max_pixels),
                DetOverflowBehavior::Downscale,
            );
        }
        let ocr = RapidOcr::new_with_runtime(config, runtime)?;
        Ok(Self {
            ocr,
            current_limits: (det_max_side, det_max_pixels),
            adaptive_limits,
        })
    }

    fn apply_limits_for_size(&mut self, width: u32, height: u32) {
        if !self.adaptive_limits {
            return;
        }
        let (max_side, max_pixels) = crate::adaptive_text_det_limits(width, height);
        self.set_det_limits(max_side, max_pixels);
    }

    pub(crate) fn set_det_limits(&mut self, max_side: u32, max_pixels: u64) -> bool {
        if self.current_limits == (max_side, max_pixels) {
            return true;
        }
        let limits = DetInputLimits::new(
            Some(max_side),
            Some(max_pixels),
            DetOverflowBehavior::Downscale,
        );
        if self.ocr.set_detector_input_limits(limits) {
            self.current_limits = (max_side, max_pixels);
            true
        } else {
            false
        }
    }

    pub(crate) fn recognize(
        &mut self,
        image_path: &Path,
        cancellation: &OcrCancellationToken,
    ) -> Result<(String, Vec<TextRegion>), OcrError> {
        if let Ok((width, height)) = image::image_dimensions(image_path) {
            self.apply_limits_for_size(width, height);
        }
        let timed = self
            .ocr
            .run_path_cancellable_timed(image_path, cancellation)?;

        let regions = timed
            .output
            .lines
            .iter()
            .map(|line| {
                let min_x = line
                    .bbox
                    .points
                    .iter()
                    .map(|point| point[0])
                    .fold(f32::INFINITY, f32::min);
                let min_y = line
                    .bbox
                    .points
                    .iter()
                    .map(|point| point[1])
                    .fold(f32::INFINITY, f32::min);
                let max_x = line
                    .bbox
                    .points
                    .iter()
                    .map(|point| point[0])
                    .fold(f32::NEG_INFINITY, f32::max);
                let max_y = line
                    .bbox
                    .points
                    .iter()
                    .map(|point| point[1])
                    .fold(f32::NEG_INFINITY, f32::max);

                TextRegion {
                    x: min_x,
                    y: min_y,
                    width: (max_x - min_x).max(0.0),
                    height: (max_y - min_y).max(0.0),
                    text: line.text.clone(),
                    confidence: line.score,
                }
            })
            .collect::<Vec<_>>();

        let text = regions
            .iter()
            .map(|region| region.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        Ok((text, regions))
    }

    pub(crate) fn recognize_image(
        &mut self,
        image: &image::RgbImage,
        cancellation: &OcrCancellationToken,
    ) -> Result<(String, Vec<TextRegion>), OcrError> {
        self.apply_limits_for_size(image.width(), image.height());
        let timed = self.ocr.run_image_cancellable_timed(image, cancellation)?;
        let regions = timed
            .output
            .lines
            .iter()
            .map(|line| {
                let min_x = line
                    .bbox
                    .points
                    .iter()
                    .map(|point| point[0])
                    .fold(f32::INFINITY, f32::min);
                let min_y = line
                    .bbox
                    .points
                    .iter()
                    .map(|point| point[1])
                    .fold(f32::INFINITY, f32::min);
                let max_x = line
                    .bbox
                    .points
                    .iter()
                    .map(|point| point[0])
                    .fold(f32::NEG_INFINITY, f32::max);
                let max_y = line
                    .bbox
                    .points
                    .iter()
                    .map(|point| point[1])
                    .fold(f32::NEG_INFINITY, f32::max);
                TextRegion {
                    x: min_x,
                    y: min_y,
                    width: (max_x - min_x).max(0.0),
                    height: (max_y - min_y).max(0.0),
                    text: line.text.clone(),
                    confidence: line.score,
                }
            })
            .collect::<Vec<_>>();
        let text = regions
            .iter()
            .map(|region| region.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Ok((text, regions))
    }
}
