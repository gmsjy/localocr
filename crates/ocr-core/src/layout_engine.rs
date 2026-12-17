use std::path::Path;

use image::RgbImage;
use image::imageops::{FilterType, resize};
use ndarray::{Array2, Array4};
use ort::session::Session;
use ort::value::TensorRef;
use rapidocr_core::OcrRuntime;

use crate::{BoundingBox, OcrCancellationToken, OcrError};

const INPUT_SIZE: u32 = 800;
const CONFIDENCE_THRESHOLD: f32 = 0.45;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutKind {
    Text,
    Formula,
    Table,
    Ignore,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutDetection {
    pub kind: LayoutKind,
    pub label: &'static str,
    pub score: f32,
    pub reading_order: f32,
    pub bbox: BoundingBox,
}

pub struct LayoutEngine {
    session: Session,
}

impl LayoutEngine {
    pub fn load(model_path: &Path, runtime: &OcrRuntime) -> Result<Self, OcrError> {
        let builder = Session::builder(runtime.environment())
            .map_err(|error| OcrError::Layout(error.to_string()))?;
        let mut builder = builder
            .with_intra_threads(4)
            .map_err(|error| OcrError::Layout(error.to_string()))?;
        let session = builder
            .commit_from_file(model_path)
            .map_err(|error| OcrError::Layout(error.to_string()))?;
        Ok(Self { session })
    }

    pub fn detect(
        &mut self,
        image: &RgbImage,
        cancellation: &OcrCancellationToken,
    ) -> Result<Vec<LayoutDetection>, OcrError> {
        cancellation.checkpoint()?;
        let width = image.width();
        let height = image.height();
        let resized = resize(image, INPUT_SIZE, INPUT_SIZE, FilterType::Triangle);
        let mut pixels = Vec::with_capacity(3 * INPUT_SIZE as usize * INPUT_SIZE as usize);
        for channel in 0..3 {
            pixels.extend(
                resized
                    .pixels()
                    .map(|pixel| f32::from(pixel[channel]) / 255.0),
            );
        }
        let input =
            Array4::from_shape_vec((1, 3, INPUT_SIZE as usize, INPUT_SIZE as usize), pixels)
                .map_err(|error| OcrError::Layout(error.to_string()))?;
        let image_shape = Array2::from_shape_vec((1, 2), vec![height as f32, width as f32])
            .map_err(|error| OcrError::Layout(error.to_string()))?;
        let scale_factor = Array2::from_shape_vec((1, 2), vec![1.0_f32, 1.0_f32])
            .map_err(|error| OcrError::Layout(error.to_string()))?;

        let outputs = self
            .session
            .run(ort::inputs![
                "image" => TensorRef::from_array_view(&input)
                    .map_err(|error| OcrError::Layout(error.to_string()))?,
                "im_shape" => TensorRef::from_array_view(&image_shape)
                    .map_err(|error| OcrError::Layout(error.to_string()))?,
                "scale_factor" => TensorRef::from_array_view(&scale_factor)
                    .map_err(|error| OcrError::Layout(error.to_string()))?
            ])
            .map_err(|error| OcrError::Layout(error.to_string()))?;
        cancellation.checkpoint()?;
        let value = outputs
            .get("fetch_name_0")
            .ok_or_else(|| OcrError::Layout("layout model returned no detections".to_string()))?;
        let view = value
            .try_extract_array::<f32>()
            .map_err(|error| OcrError::Layout(error.to_string()))?;
        let data = view
            .as_slice()
            .ok_or_else(|| OcrError::Layout("layout output is not contiguous".to_string()))?;
        let columns = view.shape().get(1).copied().unwrap_or(0);
        Ok(parse_layout_detections(
            data,
            columns,
            width,
            height,
            CONFIDENCE_THRESHOLD,
        ))
    }
}

pub(crate) fn parse_layout_detections(
    data: &[f32],
    columns: usize,
    width: u32,
    height: u32,
    threshold: f32,
) -> Vec<LayoutDetection> {
    if columns < 7 {
        return Vec::new();
    }
    let mut detections = Vec::new();
    for row in data.chunks_exact(columns) {
        let score = row[1];
        if !score.is_finite() || score < threshold {
            continue;
        }
        let class_id = row[0].round().max(0.0) as usize;
        let (kind, label) = layout_label(class_id);
        let x1 = row[2].min(row[4]).clamp(0.0, width as f32);
        let y1 = row[3].min(row[5]).clamp(0.0, height as f32);
        let x2 = row[2].max(row[4]).clamp(0.0, width as f32);
        let y2 = row[3].max(row[5]).clamp(0.0, height as f32);
        if x2 - x1 < 2.0 || y2 - y1 < 2.0 {
            continue;
        }
        detections.push(LayoutDetection {
            kind,
            label,
            score,
            reading_order: row[6],
            bbox: BoundingBox {
                x: x1,
                y: y1,
                width: x2 - x1,
                height: y2 - y1,
            },
        });
    }
    detections.sort_by(|left, right| {
        left.reading_order
            .total_cmp(&right.reading_order)
            .then_with(|| left.bbox.y.total_cmp(&right.bbox.y))
            .then_with(|| left.bbox.x.total_cmp(&right.bbox.x))
    });
    detections
}

fn layout_label(class_id: usize) -> (LayoutKind, &'static str) {
    match class_id {
        0 => (LayoutKind::Text, "abstract"),
        1 => (LayoutKind::Text, "algorithm"),
        2 => (LayoutKind::Text, "aside_text"),
        3 => (LayoutKind::Ignore, "chart"),
        4 => (LayoutKind::Text, "content"),
        5 => (LayoutKind::Formula, "display_formula"),
        6 => (LayoutKind::Text, "doc_title"),
        7 => (LayoutKind::Text, "figure_title"),
        8 => (LayoutKind::Text, "footer"),
        9 => (LayoutKind::Ignore, "footer_image"),
        10 => (LayoutKind::Text, "footnote"),
        11 => (LayoutKind::Text, "formula_number"),
        12 => (LayoutKind::Text, "header"),
        13 => (LayoutKind::Ignore, "header_image"),
        14 => (LayoutKind::Ignore, "image"),
        15 => (LayoutKind::Formula, "inline_formula"),
        16 => (LayoutKind::Text, "number"),
        17 => (LayoutKind::Text, "paragraph_title"),
        18 => (LayoutKind::Text, "reference"),
        19 => (LayoutKind::Text, "reference_content"),
        20 => (LayoutKind::Ignore, "seal"),
        21 => (LayoutKind::Table, "table"),
        22 => (LayoutKind::Text, "text"),
        23 => (LayoutKind::Text, "vertical_text"),
        24 => (LayoutKind::Text, "vision_footnote"),
        _ => (LayoutKind::Ignore, "unknown"),
    }
}

#[cfg(test)]
mod tests {
    use super::{LayoutKind, parse_layout_detections};

    #[test]
    fn parses_sorts_filters_and_clamps_layout_detections() {
        let data = [
            22.0, 0.91, 5.0, 6.0, 50.0, 20.0, 8.0, // text
            21.0, 0.97, -5.0, 10.0, 120.0, 80.0, 2.0, // table, first by reading order
            5.0, 0.20, 0.0, 0.0, 30.0, 30.0, 4.0, // filtered out
        ];
        let detections = parse_layout_detections(&data, 7, 100, 50, 0.45);
        assert_eq!(detections.len(), 2);
        assert_eq!(detections[0].kind, LayoutKind::Table);
        assert_eq!(detections[0].bbox.x, 0.0);
        assert_eq!(detections[0].bbox.height, 40.0);
        assert_eq!(detections[1].kind, LayoutKind::Text);
        assert_eq!(detections[1].label, "text");
    }
}
