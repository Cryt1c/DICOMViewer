use dicom_dictionary_std::tags;
use dicom_object::{FileDicomObject, InMemDicomObject};
use dicom_pixeldata::{ConvertOptions, PixelDecoder, VoiLutOption};
use ndarray::s;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use wasm_bindgen::prelude::*;

const UNKNOWN_PATIENT_ID: &str = "UNKNOWN";
const UNKNOWN_STUDY_INSTANCE_UID: &str = "UNKNOWN";
const UNKNOWN_SERIES_INSTANCE_UID: &str = "UNKNOWN";
const UNKNOWN_SOP_INSTANCE_UID: &str = "UNKNOWN";

/// Everything a decoded DICOM file carries across the worker boundary:
/// the decoded frame geometry, the fields needed to build the
/// patient/study/series/instance hierarchy, and the physical geometry the
/// viewer needs to reassemble frames into a volume for MPR.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessedFileMeta {
    pub width: u32,
    pub height: u32,
    pub series_instance_uid: String,
    pub acquisition_number: Option<u16>,
    pub order: f32,
    pub patient_id: String,
    pub study_instance_uid: String,
    pub study_description: Option<String>,
    pub series_number: Option<u16>,
    pub series_description: Option<String>,
    pub series_date: Option<String>,
    pub series_time: Option<String>,
    pub modality: Option<String>,
    pub body_part_examined: Option<String>,
    pub sop_instance_uid: String,
    pub instance_number: Option<u16>,
    pub table_position: Option<f32>,
    /// Z coordinate of ImagePositionPatient, the physical sort key for
    /// spatially ordered volumes.
    pub image_position_z: Option<f32>,
    pub pixel_spacing_row: Option<f32>,
    pub pixel_spacing_col: Option<f32>,
    pub slice_thickness: Option<f32>,
}

#[derive(Error, Debug)]
pub enum ProcessingError {
    #[error("Pixel data processing error: {0}")]
    DicomPixelDataError(#[from] dicom_pixeldata::Error),
}

/// A parsed DICOM file, ready to be decoded. Holding the parsed object
/// allows splitting the work into a parse and a decode step so that both
/// can be timed separately.
#[wasm_bindgen]
pub struct ParsedDicom {
    dicom_object: FileDicomObject<InMemDicomObject>,
}

#[wasm_bindgen]
impl ParsedDicom {
    #[wasm_bindgen]
    pub fn decode(&self) -> Result<ProcessedFile, JsError> {
        decode_dicom_object(&self.dicom_object).map_err(|e| JsError::new(&e.to_string()))
    }
}

#[wasm_bindgen]
pub fn parse_file(bytes: Vec<u8>) -> Result<ParsedDicom, JsError> {
    console_error_panic_hook::set_once();
    let cursor = std::io::Cursor::new(bytes);
    let dicom_object =
        dicom_object::from_reader(cursor).map_err(|e| JsError::new(&e.to_string()))?;
    Ok(ParsedDicom { dicom_object })
}

/// The result of processing one DICOM file in a worker: `meta` is a plain
/// JS object (safe to structured-clone) and `frame` hands over the decoded
/// u16 pixels so they can be transferred without a copy.
#[wasm_bindgen]
pub struct ProcessedFile {
    meta: ProcessedFileMeta,
    frame: Vec<u16>,
}

#[wasm_bindgen]
impl ProcessedFile {
    #[wasm_bindgen]
    pub fn meta(&self) -> JsValue {
        serde_wasm_bindgen::to_value(&self.meta).expect("should serialize ProcessedFileMeta")
    }

    /// Decoded frame, row-major, `width`x`height`, full resolution with the
    /// VOI LUT applied — the same conversion `dicom_volume`'s VolumeLoader
    /// performs, so the viewer can rebuild a `Volume` from the frames.
    #[wasm_bindgen]
    pub fn frame(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.frame)
    }
}

fn decode_dicom_object(
    dicom_object: &FileDicomObject<InMemDicomObject>,
) -> Result<ProcessedFile, ProcessingError> {
    let pixel_data = dicom_object.decode_pixel_data()?;
    let options = ConvertOptions::new().with_voi_lut(VoiLutOption::First);
    let frame = pixel_data
        .to_ndarray_with_options::<u16>(&options)?
        .slice_move(s![0, .., .., 0]);
    let (height, width) = frame.dim();
    // The slice starts at the buffer's first element, so the pixel buffer is
    // handed over without a copy.
    let (pixels, offset) = frame.into_raw_vec_and_offset();
    let pixels = match offset {
        // The slice starts at the buffer's first element, so the pixel buffer
        // is handed over without a copy.
        None | Some(0) => pixels,
        Some(offset) => pixels[offset..].to_vec(),
    };

    Ok(ProcessedFile {
        meta: extract_meta(dicom_object, width as u32, height as u32),
        frame: pixels,
    })
}

fn extract_meta(
    dicom_object: &FileDicomObject<InMemDicomObject>,
    width: u32,
    height: u32,
) -> ProcessedFileMeta {
    let patient_id = string_element_or(dicom_object, tags::PATIENT_ID, UNKNOWN_PATIENT_ID);
    let study_instance_uid = string_element_or(
        dicom_object,
        tags::STUDY_INSTANCE_UID,
        UNKNOWN_STUDY_INSTANCE_UID,
    );
    let study_description = optional_string_element(dicom_object, tags::STUDY_DESCRIPTION);
    let series_instance_uid = string_element_or(
        dicom_object,
        tags::SERIES_INSTANCE_UID,
        UNKNOWN_SERIES_INSTANCE_UID,
    );
    let series_number = dicom_object
        .element(tags::SERIES_NUMBER)
        .ok()
        .and_then(|element| element.to_int::<u16>().ok());
    let series_description = optional_string_element(dicom_object, tags::SERIES_DESCRIPTION);
    let series_date = dicom_object
        .element(tags::SERIES_DATE)
        .ok()
        .and_then(|element| element.to_date().ok())
        .map(|date| date.to_string());
    let series_time = dicom_object
        .element(tags::SERIES_TIME)
        .ok()
        .and_then(|element| element.to_time().ok())
        .map(|time| time.to_string());
    let modality = optional_string_element(dicom_object, tags::MODALITY);
    let body_part_examined = optional_string_element(dicom_object, tags::BODY_PART_EXAMINED);
    let sop_instance_uid = string_element_or(
        dicom_object,
        tags::SOP_INSTANCE_UID,
        UNKNOWN_SOP_INSTANCE_UID,
    );
    let instance_number = dicom_object
        .element(tags::INSTANCE_NUMBER)
        .ok()
        .and_then(|element| element.to_int::<u16>().ok());
    let table_position = dicom_object
        .element(tags::TABLE_POSITION)
        .ok()
        .and_then(|element| element.to_float32().ok());
    let acquisition_number = dicom_object
        .element(tags::ACQUISITION_NUMBER)
        .ok()
        .and_then(|element| element.to_int().ok());
    let pixel_spacing = dicom_object
        .element(tags::PIXEL_SPACING)
        .ok()
        .and_then(|element| element.to_multi_float32().ok());

    ProcessedFileMeta {
        width,
        height,
        series_instance_uid,
        acquisition_number,
        order: get_image_order(dicom_object),
        patient_id,
        study_instance_uid,
        study_description,
        series_number,
        series_description,
        series_date,
        series_time,
        modality,
        body_part_examined,
        sop_instance_uid,
        instance_number,
        table_position,
        image_position_z: pixel_position_z(dicom_object),
        pixel_spacing_row: pixel_spacing
            .as_ref()
            .and_then(|spacing| spacing.first().copied()),
        pixel_spacing_col: pixel_spacing
            .as_ref()
            .and_then(|spacing| spacing.get(1).copied()),
        slice_thickness: dicom_object
            .element(tags::SLICE_THICKNESS)
            .ok()
            .and_then(|element| element.to_float32().ok()),
    }
}

/// Physical sort key for spatially ordered volumes: the z coordinate of
/// ImagePositionPatient.
fn pixel_position_z(dicom_object: &FileDicomObject<InMemDicomObject>) -> Option<f32> {
    dicom_object
        .element(tags::IMAGE_POSITION_PATIENT)
        .ok()
        .and_then(|element| element.to_multi_float32().ok())
        .and_then(|position| position.get(2).copied())
}

/// Fallback sort key when a series carries no ImagePositionPatient: the
/// table position, else the instance number.
fn get_image_order(dicom_object: &FileDicomObject<InMemDicomObject>) -> f32 {
    let table_position = dicom_object
        .element(tags::TABLE_POSITION)
        .ok()
        .and_then(|element| element.to_float32().ok());
    if let Some(table_position) = table_position {
        table_position
    } else {
        dicom_object
            .element(tags::INSTANCE_NUMBER)
            .ok()
            .and_then(|element| element.to_float32().ok())
            .unwrap_or(0.0)
    }
}

fn string_element_or(
    dicom_object: &FileDicomObject<InMemDicomObject>,
    tag: dicom_core::Tag,
    fallback: &str,
) -> String {
    dicom_object
        .element(tag)
        .ok()
        .and_then(|element| element.to_str().ok())
        .map(|value| value.to_string())
        .unwrap_or_else(|| fallback.to_string())
}

fn optional_string_element(
    dicom_object: &FileDicomObject<InMemDicomObject>,
    tag: dicom_core::Tag,
) -> Option<String> {
    dicom_object
        .element(tag)
        .ok()
        .and_then(|element| element.to_str().ok())
        .map(|value| value.to_string())
}
