use std::path::Path;
use std::time::{Duration, Instant};

use rapidocr_core::{OcrCancellationToken, OcrRuntime};

use crate::document::{document_from_regions, single_block_document};
use crate::layout_engine::{LayoutDetection, LayoutEngine, LayoutKind};
use crate::layout_model::{LayoutModelManager, PADDLE_LAYOUT_MODEL_ID};
use crate::protocol::{ProgressInfo, ProgressStage};
use crate::rapid_engine::RapidTextEngine;
use crate::vlm_server::{VlmServerError, VlmServerSettings, VlmServerSupervisor};
use crate::{
    AppConfig, BlockContent, BlockRole, BoundingBox, DocumentBlock, OcrError, RecognitionDocument,
    RecognitionMode, RecognitionResult, Table, TextRegion, VlmConfig, parse_otsl, vlm,
};

pub struct RecognitionRuntime {
    config: AppConfig,
    onnx_runtime: Option<OcrRuntime>,
    text_engine: Option<RapidTextEngine>,
    layout_engine: Option<LayoutEngine>,
    vlm_server: VlmServerSupervisor,
}

type AutoRecognition = (
    String,
    String,
    Vec<TextRegion>,
    Option<String>,
    RecognitionDocument,
);

impl RecognitionRuntime {
    pub fn new(config: AppConfig) -> Self {
        let vlm_server = VlmServerSupervisor::new(VlmServerSettings {
            models_dir: config.models_dir.clone(),
            runtimes_dir: config.runtimes_dir.clone(),
            llama_server: None,
            health_timeout: Duration::from_secs(config.vlm.health_timeout_seconds.max(1)),
            gpu_layers: config.vlm.gpu_layers,
            threads: config.vlm.threads,
        });
        Self {
            config,
            onnx_runtime: None,
            text_engine: None,
            layout_engine: None,
            vlm_server,
        }
    }

    pub fn text_model_loaded(&self) -> bool {
        self.text_engine.is_some()
    }

    pub fn preload_text_model(&mut self) -> Result<(), OcrError> {
        if self.text_engine.is_some() {
            return Ok(());
        }
        let runtime = self.shared_ocr_runtime()?;
        self.text_engine = Some(RapidTextEngine::load(
            &self.config.models_dir,
            &runtime,
            self.config.text_threads,
            self.config.text_execution_provider,
            self.config.text_det_max_side,
            self.config.text_det_max_pixels,
            self.config.text_det_adaptive,
        )?);
        Ok(())
    }

    pub fn warmup_text_model(&mut self) -> Result<(), OcrError> {
        self.preload_text_model()?;
        let image = image::RgbImage::from_pixel(96, 48, image::Rgb([255, 255, 255]));
        let token = OcrCancellationToken::new();
        if let Some(engine) = self.text_engine.as_mut() {
            engine.recognize_image(&image, &token)?;
        }
        Ok(())
    }

    fn text_engine_for_image(&mut self, image_path: &Path) -> Result<(), OcrError> {
        let _ = image_path;
        if self.text_engine.is_some() {
            return Ok(());
        }
        let runtime = self.shared_ocr_runtime()?;
        self.text_engine = Some(RapidTextEngine::load(
            &self.config.models_dir,
            &runtime,
            self.config.text_threads,
            self.config.text_execution_provider,
            self.config.text_det_max_side,
            self.config.text_det_max_pixels,
            self.config.text_det_adaptive,
        )?);
        Ok(())
    }

    pub fn vlm_server_running(&self) -> bool {
        self.vlm_server.is_running()
    }

    pub fn stop_idle_vlm(&mut self, idle_timeout: Duration) {
        self.vlm_server.stop_idle(idle_timeout);
    }

    pub fn stop_vlm(&mut self) {
        self.vlm_server.stop();
    }

    pub fn recognize(
        &mut self,
        mode: RecognitionMode,
        image_path: &Path,
        cancellation: &OcrCancellationToken,
    ) -> Result<RecognitionResult, OcrError> {
        self.recognize_with_progress(mode, image_path, cancellation, &mut |_| {})
    }

    pub fn recognize_with_progress(
        &mut self,
        mode: RecognitionMode,
        image_path: &Path,
        cancellation: &OcrCancellationToken,
        progress: &mut dyn FnMut(ProgressInfo),
    ) -> Result<RecognitionResult, OcrError> {
        self.recognize_with_stream(mode, image_path, cancellation, progress, &mut |_| {})
    }

    pub fn recognize_with_stream(
        &mut self,
        mode: RecognitionMode,
        image_path: &Path,
        cancellation: &OcrCancellationToken,
        progress: &mut dyn FnMut(ProgressInfo),
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<RecognitionResult, OcrError> {
        cancellation.checkpoint()?;
        let started = Instant::now();

        let (engine, text, regions, note, document) = match mode {
            RecognitionMode::Text => {
                self.text_engine_for_image(image_path)?;
                cancellation.checkpoint()?;
                let (text, regions) = self
                    .text_engine
                    .as_mut()
                    .expect("text engine was just initialized")
                    .recognize(image_path, cancellation)?;
                let engine = "PP-OCRv6 Small / ONNX Runtime".to_string();
                let document = document_from_regions(&regions, &engine);
                (engine, text, regions, None, document)
            }
            RecognitionMode::Auto => {
                self.recognize_auto(image_path, cancellation, progress, on_delta)?
            }
            RecognitionMode::Formula | RecognitionMode::Table | RecognitionMode::Handwriting => {
                let mut vlm_config = self.config.vlm.clone();
                let managed = vlm_config.managed_startup;
                if managed {
                    let endpoint = self
                        .vlm_server
                        .ensure_started(cancellation)
                        .map_err(|error| map_vlm_server_error(error, cancellation))?;
                    vlm_config.endpoint = endpoint.endpoint;
                    vlm_config.api_key = Some(endpoint.api_key);
                }
                progress(ProgressInfo::stage(ProgressStage::Recognizing));
                let (text, table_note) = if mode == RecognitionMode::Table {
                    self.recognize_table_region(image_path, &vlm_config, cancellation, on_delta)?
                } else {
                    (
                        vlm::recognize_stream(
                            mode,
                            image_path,
                            &vlm_config,
                            cancellation,
                            on_delta,
                        )?,
                        None,
                    )
                };
                if managed {
                    self.vlm_server.mark_used();
                }
                cancellation.checkpoint()?;
                let engine = "Local VLM / OpenAI-compatible".to_string();
                let (content, note, warnings) = match mode {
                    RecognitionMode::Formula => (
                        BlockContent::Formula {
                            latex: text.clone(),
                            display: true,
                        },
                        Some("公式识别结果为模型原始输出，请对照原图复核".to_string()),
                        Vec::new(),
                    ),
                    RecognitionMode::Table => match parse_otsl(&text) {
                        Ok(table) => (BlockContent::Table(table), table_note, Vec::new()),
                        Err(error) => {
                            let note = match &table_note {
                                Some(prefix) => format!(
                                    "{prefix}；模型输出不是有效的 OTSL 表格：{error}；已保留原始文本"
                                ),
                                None => {
                                    format!("模型输出不是有效的 OTSL 表格：{error}；已保留原始文本")
                                }
                            };
                            (
                                BlockContent::Text { text: text.clone() },
                                Some(note),
                                vec![error.to_string()],
                            )
                        }
                    },
                    RecognitionMode::Handwriting => (
                        BlockContent::Handwriting { text: text.clone() },
                        Some("自然手写结果建议对照原图逐字复核".to_string()),
                        Vec::new(),
                    ),
                    RecognitionMode::Text | RecognitionMode::Auto => {
                        unreachable!("single-engine modes are handled above")
                    }
                };
                let document =
                    single_block_document(BlockRole::from(mode), content, &engine, warnings);
                (engine, text, Vec::new(), note, document)
            }
        };

        cancellation.checkpoint()?;
        Ok(RecognitionResult {
            mode,
            engine,
            text,
            regions,
            elapsed_ms: started.elapsed().as_millis() as u64,
            note,
            document,
        })
    }

    fn recognize_auto(
        &mut self,
        image_path: &Path,
        cancellation: &OcrCancellationToken,
        progress: &mut dyn FnMut(ProgressInfo),
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<AutoRecognition, OcrError> {
        let runtime = self.shared_ocr_runtime()?;
        let image = image::open(image_path).map_err(OcrError::Image)?.to_rgb8();
        if self.text_engine.is_none() {
            self.text_engine = Some(RapidTextEngine::load(
                &self.config.models_dir,
                &runtime,
                self.config.text_threads,
                self.config.text_execution_provider,
                self.config.text_det_max_side,
                self.config.text_det_max_pixels,
                self.config.text_det_adaptive,
            )?);
        }
        progress(ProgressInfo::stage(ProgressStage::Recognizing));
        let (_, probe_regions) = self
            .text_engine
            .as_mut()
            .expect("text engine was loaded for automatic routing")
            .recognize_image(&image, cancellation)?;
        if should_use_text_fast_path(&probe_regions) {
            let text = format_text_regions(&probe_regions);
            let engine = "PP-OCRv6 Small / ONNX Runtime · 纯文字快速路径".to_string();
            let document = document_from_regions(&probe_regions, &engine);
            return Ok((engine, text, probe_regions, None, document));
        }

        let manager = LayoutModelManager::new(&self.config.models_dir)
            .map_err(|error| OcrError::ModelMissing(format!("无法访问版面模型目录：{error}")))?;
        let installed = manager
            .installed_model(PADDLE_LAYOUT_MODEL_ID)
            .ok_or_else(|| {
                OcrError::ModelMissing(
                    "智能识别检测到复杂版面，需要 PP-DocLayoutV3 版面模型；请在模型中心或使用 `localocr-cli layout install` 安装"
                        .to_string(),
                )
            })?;
        if self.layout_engine.is_none() {
            self.layout_engine = Some(LayoutEngine::load(
                &installed.model_path(&self.config.models_dir),
                &runtime,
            )?);
        }
        let detections = self
            .layout_engine
            .as_mut()
            .expect("layout engine was just loaded")
            .detect(&image, cancellation)?;
        progress(ProgressInfo::stage(ProgressStage::Recognizing));
        let needs_text = detections
            .iter()
            .any(|detection| detection.kind == LayoutKind::Text);
        let needs_vlm = detections
            .iter()
            .any(|detection| matches!(detection.kind, LayoutKind::Formula | LayoutKind::Table));
        let page_text_regions = if needs_text {
            assigned_text_regions(&detections, &probe_regions)
        } else {
            Vec::new()
        };
        let vlm_config = if needs_vlm {
            Some(prepare_vlm_config(
                &self.config.vlm,
                &mut self.vlm_server,
                cancellation,
            )?)
        } else {
            None
        };

        let mut blocks = Vec::new();
        let mut text_regions = Vec::new();
        let mut ignored = 0usize;
        let mut structured = 0usize;
        let structured_total = detections
            .iter()
            .filter(|detection| matches!(detection.kind, LayoutKind::Formula | LayoutKind::Table))
            .count();
        for (detection_index, detection) in detections.into_iter().enumerate() {
            cancellation.checkpoint()?;
            match detection.kind {
                LayoutKind::Ignore => {
                    ignored += 1;
                }
                LayoutKind::Text => {
                    let regions = page_text_regions
                        .get(detection_index)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let text = format_text_regions(regions);
                    if text.is_empty() {
                        ignored += 1;
                        continue;
                    }
                    text_regions.extend(regions.iter().cloned());
                    blocks.push(auto_block(
                        blocks.len(),
                        LayoutKind::Text,
                        detection.bbox,
                        BlockContent::Text { text },
                        "PP-OCRv6 Small / ONNX Runtime",
                        Vec::new(),
                    ));
                }
                LayoutKind::Formula | LayoutKind::Table => {
                    structured += 1;
                    progress(ProgressInfo::region(
                        ProgressStage::Recognizing,
                        structured,
                        structured_total,
                        if detection.kind == LayoutKind::Formula {
                            "formula"
                        } else {
                            "table"
                        },
                    ));
                    let (crop, _, _) = crop_region(&image, &detection.bbox, 8);
                    let config = vlm_config
                        .as_ref()
                        .expect("VLM configuration was loaded for structured regions");
                    if structured > 1 {
                        on_delta("\n\n");
                    }
                    if detection.kind == LayoutKind::Formula {
                        let output = vlm::recognize_image_stream(
                            RecognitionMode::Formula,
                            &crop,
                            config,
                            cancellation,
                            on_delta,
                        )?;
                        blocks.push(auto_block(
                            blocks.len(),
                            LayoutKind::Formula,
                            detection.bbox,
                            BlockContent::Formula {
                                latex: output,
                                display: true,
                            },
                            "Local VLM / OpenAI-compatible",
                            Vec::new(),
                        ));
                    } else {
                        let output = vlm::recognize_image_stream(
                            RecognitionMode::Table,
                            &crop,
                            config,
                            cancellation,
                            on_delta,
                        )?;
                        match parse_otsl(&output) {
                            Ok(table) => blocks.push(auto_block(
                                blocks.len(),
                                LayoutKind::Table,
                                detection.bbox,
                                BlockContent::Table(table),
                                "Local VLM / OpenAI-compatible",
                                Vec::new(),
                            )),
                            Err(error) => blocks.push(auto_block(
                                blocks.len(),
                                LayoutKind::Table,
                                detection.bbox,
                                BlockContent::Text { text: output },
                                "Local VLM / OpenAI-compatible",
                                vec![format!("模型输出不是有效的 OTSL 表格：{error}")],
                            )),
                        }
                    }
                }
            }
        }
        if structured > 0
            && vlm_config
                .as_ref()
                .is_some_and(|config| config.managed_startup)
        {
            self.vlm_server.mark_used();
        }
        cancellation.checkpoint()?;
        let document = RecognitionDocument::single_page(blocks);
        let text = document_text(&document);
        let note = format!(
            "智能识别检测到结构信号，使用 PP-DocLayoutV3 + PP-OCRv6 + PaddleOCR-VL；{structured} 个结构化区域交由 VLM，忽略 {ignored} 个图像/装饰区域。自然手写请切换到“手写识别”模式。"
        );
        Ok((
            "PP-DocLayoutV3 + 混合引擎".to_string(),
            text,
            text_regions,
            Some(note),
            document,
        ))
    }

    fn recognize_table_region(
        &mut self,
        image_path: &Path,
        config: &VlmConfig,
        cancellation: &OcrCancellationToken,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<(String, Option<String>), OcrError> {
        if std::env::var_os("LOCALOCR_TABLE_CROP")
            .and_then(|value| value.to_str().map(|s| s == "0"))
            .unwrap_or(false)
        {
            return Ok((
                vlm::recognize_stream(
                    RecognitionMode::Table,
                    image_path,
                    config,
                    cancellation,
                    on_delta,
                )?,
                Some("已按设置跳过表格裁剪（整图送 VLM）".to_string()),
            ));
        }
        let Some(installed) = LayoutModelManager::new(&self.config.models_dir)
            .ok()
            .and_then(|manager| manager.installed_model(PADDLE_LAYOUT_MODEL_ID))
        else {
            return Ok((
                vlm::recognize_stream(
                    RecognitionMode::Table,
                    image_path,
                    config,
                    cancellation,
                    on_delta,
                )?,
                None,
            ));
        };
        let runtime = self.shared_ocr_runtime()?;
        if self.layout_engine.is_none() {
            self.layout_engine = Some(LayoutEngine::load(
                &installed.model_path(&self.config.models_dir),
                &runtime,
            )?);
        }
        let image = image::open(image_path).map_err(OcrError::Image)?.to_rgb8();
        let detections = self
            .layout_engine
            .as_mut()
            .expect("layout engine was just loaded")
            .detect(&image, cancellation)?;
        let Some((bbox, table_count)) =
            select_table_crop(&detections, image.width(), image.height())
        else {
            return Ok((
                vlm::recognize_stream(
                    RecognitionMode::Table,
                    image_path,
                    config,
                    cancellation,
                    on_delta,
                )?,
                None,
            ));
        };
        let (crop, _, _) = crop_region(&image, &bbox, 8);
        let text = vlm::recognize_image_stream(
            RecognitionMode::Table,
            &crop,
            config,
            cancellation,
            on_delta,
        )?;
        Ok((
            text,
            Some(format!(
                "已按 PP-DocLayoutV3 裁剪 {table_count} 个表格区域后识别"
            )),
        ))
    }

    fn shared_ocr_runtime(&mut self) -> Result<OcrRuntime, OcrError> {
        if self.onnx_runtime.is_none() {
            self.onnx_runtime = Some(OcrRuntime::new()?);
        }
        Ok(self
            .onnx_runtime
            .as_ref()
            .expect("runtime was initialized")
            .clone())
    }
}

fn select_table_crop(
    detections: &[LayoutDetection],
    width: u32,
    height: u32,
) -> Option<(BoundingBox, usize)> {
    let tables = detections
        .iter()
        .filter(|detection| detection.kind == LayoutKind::Table)
        .collect::<Vec<_>>();
    if tables.is_empty() {
        return None;
    }
    let mut x1 = f32::INFINITY;
    let mut y1 = f32::INFINITY;
    let mut x2 = f32::NEG_INFINITY;
    let mut y2 = f32::NEG_INFINITY;
    for table in &tables {
        x1 = x1.min(table.bbox.x);
        y1 = y1.min(table.bbox.y);
        x2 = x2.max(table.bbox.x + table.bbox.width);
        y2 = y2.max(table.bbox.y + table.bbox.height);
    }
    x1 = x1.clamp(0.0, width as f32);
    y1 = y1.clamp(0.0, height as f32);
    x2 = x2.clamp(0.0, width as f32);
    y2 = y2.clamp(0.0, height as f32);
    let crop_width = x2 - x1;
    let crop_height = y2 - y1;
    if crop_width < 24.0 || crop_height < 24.0 {
        return None;
    }
    let page_area = f64::from(width.max(1)) * f64::from(height.max(1));
    let crop_area = f64::from(crop_width) * f64::from(crop_height);
    if crop_area < page_area * 0.02 || crop_area > page_area * 0.985 {
        return None;
    }
    Some((
        BoundingBox {
            x: x1,
            y: y1,
            width: crop_width,
            height: crop_height,
        },
        tables.len(),
    ))
}

const AUTO_FAST_PATH_MIN_CONFIDENCE: f32 = 0.85;
const AUTO_FAST_PATH_MAX_ASCII_MATH_RATIO: f32 = 0.12;
const AUTO_FAST_PATH_MAX_SHORT_FRAGMENT_RATIO: f32 = 0.5;
const AUTO_FAST_PATH_MAX_LOW_CONFIDENCE_RATIO: f32 = 0.10;

fn should_use_text_fast_path(regions: &[TextRegion]) -> bool {
    let regions = regions
        .iter()
        .filter(|region| !region.text.trim().is_empty())
        .collect::<Vec<_>>();
    if regions.is_empty() {
        return false;
    }
    let low_confidence = regions
        .iter()
        .filter(|region| {
            !region.confidence.is_finite() || region.confidence < AUTO_FAST_PATH_MIN_CONFIDENCE
        })
        .count();
    if low_confidence as f32 / regions.len() as f32 > AUTO_FAST_PATH_MAX_LOW_CONFIDENCE_RATIO {
        return false;
    }

    let mut total_chars = 0usize;
    let mut ascii_math_chars = 0usize;
    let mut short_fragments = 0usize;
    for region in &regions {
        let chars = region
            .text
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<Vec<_>>();
        if chars.len() <= 3 {
            short_fragments += 1;
        }
        for character in chars {
            total_chars += 1;
            if is_strong_math_symbol(character) {
                return false;
            }
            if "=+*/^_{}\\|<>".contains(character) {
                ascii_math_chars += 1;
            }
        }
    }
    !(total_chars == 0
        || ascii_math_chars as f32 / total_chars as f32 >= AUTO_FAST_PATH_MAX_ASCII_MATH_RATIO
        || (regions.len() >= 2
            && short_fragments as f32 / regions.len() as f32
                >= AUTO_FAST_PATH_MAX_SHORT_FRAGMENT_RATIO)
        || has_side_by_side_regions(&regions))
}

fn is_strong_math_symbol(character: char) -> bool {
    "√∞∫∑∏π²³±×÷≈≠≤≥∈∂∇αβγθλμσφω".contains(character)
}

fn has_side_by_side_regions(regions: &[&TextRegion]) -> bool {
    let mut paired = vec![false; regions.len()];
    for (index, left) in regions.iter().enumerate() {
        for (other_index, right) in regions.iter().enumerate().skip(index + 1) {
            let minimum_height = left.height.min(right.height).max(1.0);
            let maximum_height = left.height.max(right.height).max(1.0);
            let left_center = left.y + left.height * 0.5;
            let right_center = right.y + right.height * 0.5;
            let horizontal_gap = if left.x + left.width < right.x {
                right.x - (left.x + left.width)
            } else if right.x + right.width < left.x {
                left.x - (right.x + right.width)
            } else {
                0.0
            };
            if (left_center - right_center).abs() <= maximum_height
                && horizontal_gap > minimum_height * 0.7
            {
                paired[index] = true;
                paired[other_index] = true;
            }
        }
    }
    paired.into_iter().filter(|value| *value).count() >= 4
}

fn assigned_text_regions(
    detections: &[LayoutDetection],
    regions: &[TextRegion],
) -> Vec<Vec<TextRegion>> {
    let mut assigned = vec![Vec::new(); detections.len()];
    for region in regions {
        let center_x = region.x + region.width * 0.5;
        let center_y = region.y + region.height * 0.5;
        let mut best: Option<(usize, f32)> = None;
        for (index, detection) in detections.iter().enumerate() {
            if center_x < detection.bbox.x
                || center_x > detection.bbox.x + detection.bbox.width
                || center_y < detection.bbox.y
                || center_y > detection.bbox.y + detection.bbox.height
            {
                continue;
            }
            let area = detection.bbox.width.max(0.0) * detection.bbox.height.max(0.0);
            if best.is_none_or(|(best_index, best_area)| {
                area < best_area || (area == best_area && index < best_index)
            }) {
                best = Some((index, area));
            }
        }
        if let Some((index, _)) = best
            && detections[index].kind == LayoutKind::Text
        {
            assigned[index].push(region.clone());
        }
    }
    assigned
}

fn format_text_regions(regions: &[TextRegion]) -> String {
    if regions.is_empty() {
        return String::new();
    }

    let mut ordered = regions.iter().collect::<Vec<_>>();
    ordered.sort_by(|left, right| {
        let left_center = left.y + left.height * 0.5;
        let right_center = right.y + right.height * 0.5;
        left_center
            .total_cmp(&right_center)
            .then_with(|| left.x.total_cmp(&right.x))
    });

    struct TextLine<'a> {
        regions: Vec<&'a TextRegion>,
        top: f32,
        bottom: f32,
        left: f32,
        right: f32,
    }

    let mut lines: Vec<TextLine<'_>> = Vec::new();
    for region in ordered {
        let top = region.y;
        let bottom = region.y + region.height.max(1.0);
        let left = region.x;
        let right = region.x + region.width.max(1.0);
        let best_line = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                let overlap = bottom.min(line.bottom) - top.max(line.top);
                let minimum_height = region.height.min(line.bottom - line.top).max(1.0);
                let horizontal_gap = if right < line.left {
                    line.left - right
                } else if line.right < left {
                    left - line.right
                } else {
                    0.0
                };
                let maximum_gap = region.height.max(line.bottom - line.top).max(1.0) * 4.0;
                if overlap >= minimum_height * 0.5 && horizontal_gap <= maximum_gap {
                    let center = (top + bottom) * 0.5;
                    let line_center = (line.top + line.bottom) * 0.5;
                    Some((index, (center - line_center).abs()))
                } else {
                    None
                }
            })
            .min_by(|left, right| left.1.total_cmp(&right.1))
            .map(|(index, _)| index);
        if let Some(index) = best_line {
            let line = &mut lines[index];
            line.regions.push(region);
            line.top = line.top.min(top);
            line.bottom = line.bottom.max(bottom);
            line.left = line.left.min(left);
            line.right = line.right.max(right);
        } else {
            lines.push(TextLine {
                regions: vec![region],
                top,
                bottom,
                left,
                right,
            });
        }
    }
    lines.sort_by(|left, right| {
        left.top
            .total_cmp(&right.top)
            .then_with(|| left.left.total_cmp(&right.left))
    });

    lines
        .into_iter()
        .filter_map(|mut line| {
            line.regions
                .sort_by(|left, right| left.x.total_cmp(&right.x));
            let text = line
                .regions
                .into_iter()
                .fold(String::new(), |mut output, region| {
                    append_text_fragment(&mut output, &region.text);
                    output
                });
            (!text.is_empty()).then_some(text)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn append_text_fragment(output: &mut String, fragment: &str) {
    let fragment = fragment.trim();
    if fragment.is_empty() {
        return;
    }
    if !output.is_empty() && needs_fragment_space(output, fragment) {
        output.push(' ');
    }
    output.push_str(fragment);
}

fn needs_fragment_space(left: &str, right: &str) -> bool {
    let Some(left_char) = left.chars().last() else {
        return false;
    };
    let Some(right_char) = right.chars().next() else {
        return false;
    };
    let left_ascii = left_char.is_ascii_alphanumeric();
    let right_ascii = right_char.is_ascii_alphanumeric();
    (left_ascii && right_ascii)
        || (left_ascii && is_cjk_ideograph(right_char))
        || (is_cjk_ideograph(left_char) && right_ascii)
}

fn is_cjk_ideograph(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
    )
}

fn prepare_vlm_config(
    config: &VlmConfig,
    server: &mut VlmServerSupervisor,
    cancellation: &OcrCancellationToken,
) -> Result<VlmConfig, OcrError> {
    let mut config = config.clone();
    if config.managed_startup {
        let endpoint = server
            .ensure_started(cancellation)
            .map_err(|error| map_vlm_server_error(error, cancellation))?;
        config.endpoint = endpoint.endpoint;
        config.api_key = Some(endpoint.api_key);
    }
    Ok(config)
}

fn map_vlm_server_error(error: VlmServerError, cancellation: &OcrCancellationToken) -> OcrError {
    if cancellation.is_cancelled() {
        return OcrError::Cancelled;
    }
    match error {
        VlmServerError::ModelMissing | VlmServerError::RuntimeMissing(_) => {
            OcrError::ModelMissing(error.to_string())
        }
        other => OcrError::VlmTransport(other.to_string()),
    }
}

fn crop_region(
    image: &image::RgbImage,
    bbox: &BoundingBox,
    padding: u32,
) -> (image::RgbImage, u32, u32) {
    let image_width = image.width();
    let image_height = image.height();
    let x = (bbox.x.floor() as i64 - i64::from(padding)).clamp(0, i64::from(image_width - 1));
    let y = (bbox.y.floor() as i64 - i64::from(padding)).clamp(0, i64::from(image_height - 1));
    let right = (bbox.x + bbox.width).ceil() as i64 + i64::from(padding);
    let bottom = (bbox.y + bbox.height).ceil() as i64 + i64::from(padding);
    let width = (right.clamp(x + 1, i64::from(image_width)) - x) as u32;
    let height = (bottom.clamp(y + 1, i64::from(image_height)) - y) as u32;
    (
        image::imageops::crop_imm(image, x as u32, y as u32, width, height).to_image(),
        x as u32,
        y as u32,
    )
}

fn auto_block(
    index: usize,
    kind: LayoutKind,
    bbox: BoundingBox,
    content: BlockContent,
    engine_id: &str,
    warnings: Vec<String>,
) -> DocumentBlock {
    DocumentBlock {
        id: format!("auto-{}", index + 1),
        role: match kind {
            LayoutKind::Text => BlockRole::Text,
            LayoutKind::Formula => BlockRole::Formula,
            LayoutKind::Table => BlockRole::Table,
            LayoutKind::Ignore => BlockRole::Text,
        },
        bbox: Some(bbox),
        content,
        engine_id: engine_id.to_string(),
        warnings,
    }
}

fn document_text(document: &RecognitionDocument) -> String {
    document
        .pages
        .iter()
        .flat_map(|page| page.blocks.iter())
        .map(|block| match &block.content {
            BlockContent::Text { text } | BlockContent::Handwriting { text } => text.clone(),
            BlockContent::Formula { latex, .. } => latex.clone(),
            BlockContent::Table(table) => table_to_markdown_plain(table),
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn table_to_markdown_plain(table: &Table) -> String {
    crate::table_to_markdown(table).text
}

#[cfg(test)]
mod tests {
    use super::{
        assigned_text_regions, format_text_regions, map_vlm_server_error, select_table_crop,
        should_use_text_fast_path,
    };
    use crate::vlm_server::VlmServerError;
    use crate::{
        BoundingBox, LayoutDetection, LayoutKind, OcrCancellationToken, OcrError, TextRegion,
    };

    fn text_region(x: f32, y: f32, width: f32, height: f32, text: &str) -> TextRegion {
        TextRegion {
            x,
            y,
            width,
            height,
            text: text.to_string(),
            confidence: 0.9,
        }
    }

    fn layout_detection(
        kind: LayoutKind,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> LayoutDetection {
        LayoutDetection {
            kind,
            label: "test",
            score: 0.9,
            reading_order: 0.0,
            bbox: BoundingBox {
                x,
                y,
                width,
                height,
            },
        }
    }

    #[test]
    fn assigns_page_regions_to_the_smallest_containing_text_block() {
        let detections = [
            layout_detection(LayoutKind::Text, 0.0, 0.0, 200.0, 100.0),
            layout_detection(LayoutKind::Text, 0.0, 0.0, 90.0, 40.0),
            layout_detection(LayoutKind::Table, 100.0, 0.0, 100.0, 100.0),
        ];
        let regions = [
            text_region(10.0, 10.0, 60.0, 20.0, "标题"),
            text_region(130.0, 10.0, 50.0, 20.0, "表格内容"),
            text_region(230.0, 10.0, 50.0, 20.0, "页外内容"),
        ];

        let assigned = assigned_text_regions(&detections, &regions);
        assert!(assigned[0].is_empty());
        assert_eq!(assigned[1].len(), 1);
        assert_eq!(assigned[1][0].text, "标题");
        assert!(assigned[2].is_empty());
    }

    #[test]
    fn formats_line_fragments_and_separates_distant_lines() {
        let regions = [
            text_region(220.0, 12.0, 80.0, 20.0, "2026"),
            text_region(10.0, 12.0, 220.0, 20.0, "年度项目总结"),
            text_region(10.0, 60.0, 120.0, 20.0, "正文第一行"),
        ];

        assert_eq!(
            format_text_regions(&regions),
            "年度项目总结 2026\n正文第一行"
        );
    }

    #[test]
    fn text_fast_path_tolerates_a_low_confidence_outlier() {
        let plain_text = [
            text_region(20.0, 20.0, 520.0, 32.0, "LocalOCR 本地识别测试 2026"),
            text_region(20.0, 70.0, 520.0, 32.0, "Handwriting / Formula / Table"),
        ];
        assert!(should_use_text_fast_path(&plain_text));

        let mut mostly_confident = (0..10)
            .map(|index| text_region(20.0, index as f32 * 40.0, 520.0, 32.0, "正文行内容"))
            .collect::<Vec<_>>();
        mostly_confident[3].confidence = 0.72;
        assert!(should_use_text_fast_path(&mostly_confident));

        let mostly_low_confidence = mostly_confident
            .iter()
            .map(|region| TextRegion {
                confidence: 0.60,
                ..region.clone()
            })
            .collect::<Vec<_>>();
        assert!(!should_use_text_fast_path(&mostly_low_confidence));
    }

    #[test]
    fn text_fast_path_rejects_formula_fragments_and_tables() {
        let formula = [
            text_region(30.0, 20.0, 40.0, 32.0, "√π"),
            text_region(90.0, 20.0, 40.0, 32.0, "-x²"),
            text_region(150.0, 20.0, 30.0, 32.0, "dx"),
        ];
        assert!(!should_use_text_fast_path(&formula));

        let table = [
            text_region(20.0, 20.0, 80.0, 28.0, "区域"),
            text_region(220.0, 20.0, 80.0, 28.0, "金额"),
            text_region(20.0, 70.0, 80.0, 28.0, "华东"),
            text_region(220.0, 70.0, 80.0, 28.0, "128.5"),
        ];
        assert!(!should_use_text_fast_path(&table));
    }

    #[test]
    fn text_fast_path_rejects_skewed_two_page_spreads() {
        let mut spread = Vec::new();
        for index in 0..6 {
            spread.push(text_region(
                20.0,
                100.0 + index as f32 * 40.0,
                450.0,
                30.0,
                "左页正文内容",
            ));
            spread.push(text_region(
                620.0,
                125.0 + index as f32 * 40.0,
                420.0,
                30.0,
                "右页正文内容",
            ));
        }
        assert!(!should_use_text_fast_path(&spread));
    }

    #[test]
    fn selects_the_union_of_table_regions_for_vlm_cropping() {
        let detections = [
            layout_detection(LayoutKind::Text, 0.0, 0.0, 200.0, 50.0),
            layout_detection(LayoutKind::Table, 40.0, 120.0, 300.0, 180.0),
            layout_detection(LayoutKind::Table, 360.0, 500.0, 200.0, 120.0),
        ];
        let (bbox, count) =
            select_table_crop(&detections, 1000, 1000).expect("tables should be cropped");
        assert_eq!(count, 2);
        assert_eq!(bbox.x, 40.0);
        assert_eq!(bbox.y, 120.0);
        assert_eq!(bbox.width, 520.0);
        assert_eq!(bbox.height, 500.0);
    }

    #[test]
    fn skips_table_cropping_without_tables_or_when_it_covers_the_page() {
        let text_only = [layout_detection(LayoutKind::Text, 0.0, 0.0, 1000.0, 1000.0)];
        assert!(select_table_crop(&text_only, 1000, 1000).is_none());

        let full_page_table = [layout_detection(LayoutKind::Table, 2.0, 2.0, 996.0, 996.0)];
        assert!(select_table_crop(&full_page_table, 1000, 1000).is_none());
    }

    #[test]
    fn cancelled_vlm_startup_remains_a_cancellation() {
        let cancellation = OcrCancellationToken::new();
        cancellation.cancel();
        let error = map_vlm_server_error(VlmServerError::Cancelled, &cancellation);
        assert!(matches!(error, OcrError::Cancelled));
    }

    #[test]
    fn adds_spaces_between_ascii_words_without_breaking_cjk_text() {
        let regions = [
            text_region(0.0, 0.0, 40.0, 20.0, "Hello"),
            text_region(42.0, 0.0, 46.0, 20.0, "world"),
            text_region(0.0, 30.0, 40.0, 20.0, "中文"),
            text_region(42.0, 30.0, 40.0, 20.0, "内容"),
        ];

        assert_eq!(format_text_regions(&regions), "Hello world\n中文内容");
    }
}
