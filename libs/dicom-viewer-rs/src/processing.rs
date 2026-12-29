use dicom_dictionary_std::tags;
use dicom_object::{FileDicomObject, InMemDicomObject};
use dicom_pixeldata::{ConvertOptions, PixelDecoder, VoiLutOption};
use ndarray::s;
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

const UNKNOWN_PATIENT_ID: &str = "UNKNOWN";
const UNKNOWN_STUDY_INSTANCE_UID: &str = "UNKNOWN";
const UNKNOWN_SERIES_INSTANCE_UID: &str = "UNKNOWN";
const UNKNOWN_SOP_INSTANCE_UID: &str = "UNKNOWN";

/// Offset applied to signed samples (CT Hounsfield units) so they fit the
/// volume's u16 element type. Must match `dicom_volume::volume_loader`.
pub const SIGNED_STORAGE_OFFSET: i32 = 32768;

/// Everything a worker-decoded DICOM file carries across the worker
/// boundary: the raw (un-windowed) `u16` frame plus every field the main
/// thread needs to build the patient/study/series/instance hierarchy and
/// assemble the frame into its series volume.
///
/// Field names are kept in snake_case on the JS side (no serde rename) to
/// round-trip cheaply through `serde_wasm_bindgen`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessedFileMeta {
    pub rows: u32,
    pub cols: u32,
    pub series_instance_uid: String,
    pub acquisition_number: Option<u16>,
    /// `ImagePositionPatient` of the frame, mm.
    pub image_position_patient: Option<[f32; 3]>,
    /// Row/column direction cosines (`ImageOrientationPatient`).
    pub image_orientation_patient: Option<[f32; 6]>,
    /// `PixelSpacing` as `(row_spacing, col_spacing)`, mm.
    pub pixel_spacing: Option<(f32, f32)>,
    pub slice_thickness: Option<f32>,
    /// Whether the samples are stored signed (`PixelRepresentation` = 1).
    pub signed: bool,
    /// Default VOI window `(center, width)` declared by this file.
    pub default_window: Option<(f32, f32)>,
    pub instance_number: Option<i32>,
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
    pub table_position: Option<f32>,
}

impl ProcessedFileMeta {
    /// Hierarchy fields only, read from a parsed object on the main thread
    /// (the single-threaded `read_files` path). Pixel/geometry fields stay
    /// at their defaults - they are irrelevant for hierarchy building, the
    /// volume there is assembled straight from the objects.
    pub fn hierarchy_only(dicom_object: &FileDicomObject<InMemDicomObject>) -> Self {
        ProcessedFileMeta {
            rows: 0,
            cols: 0,
            series_instance_uid: string_element_or(
                dicom_object,
                tags::SERIES_INSTANCE_UID,
                UNKNOWN_SERIES_INSTANCE_UID,
            ),
            acquisition_number: dicom_object
                .element(tags::ACQUISITION_NUMBER)
                .ok()
                .and_then(|element| element.to_int().ok()),
            image_position_patient: None,
            image_orientation_patient: None,
            pixel_spacing: None,
            slice_thickness: None,
            signed: false,
            default_window: None,
            instance_number: dicom_object
                .element(tags::INSTANCE_NUMBER)
                .ok()
                .and_then(|element| element.to_int::<i32>().ok()),
            patient_id: string_element_or(dicom_object, tags::PATIENT_ID, UNKNOWN_PATIENT_ID),
            study_instance_uid: string_element_or(
                dicom_object,
                tags::STUDY_INSTANCE_UID,
                UNKNOWN_STUDY_INSTANCE_UID,
            ),
            study_description: optional_string_element(dicom_object, tags::STUDY_DESCRIPTION),
            series_number: dicom_object
                .element(tags::SERIES_NUMBER)
                .ok()
                .and_then(|element| element.to_int::<u16>().ok()),
            series_description: optional_string_element(dicom_object, tags::SERIES_DESCRIPTION),
            series_date: dicom_object
                .element(tags::SERIES_DATE)
                .ok()
                .and_then(|element| element.to_date().ok())
                .map(|date| date.to_string()),
            series_time: dicom_object
                .element(tags::SERIES_TIME)
                .ok()
                .and_then(|element| element.to_time().ok())
                .map(|time| time.to_string()),
            modality: optional_string_element(dicom_object, tags::MODALITY),
            body_part_examined: optional_string_element(dicom_object, tags::BODY_PART_EXAMINED),
            sop_instance_uid: string_element_or(
                dicom_object,
                tags::SOP_INSTANCE_UID,
                UNKNOWN_SOP_INSTANCE_UID,
            ),
            table_position: dicom_object
                .element(tags::TABLE_POSITION)
                .ok()
                .and_then(|element| element.to_float32().ok()),
        }
    }
}

/// A parsed DICOM file, ready to be decoded. Holding the parsed object
/// allows splitting the work into a parse and a decode step so that both
/// can be timed separately - and so that a worker can parse one file and
/// hand the decode result over without keeping the object alive.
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
/// JS object (safe to structured-clone) and `pixels` hands over the raw
/// u16 frame so it can be transferred without a copy.
#[wasm_bindgen]
pub struct ProcessedFile {
    meta: ProcessedFileMeta,
    pixels: Vec<u16>,
}

impl ProcessedFile {
    pub(crate) fn parts(self) -> (ProcessedFileMeta, Vec<u16>) {
        (self.meta, self.pixels)
    }
}

#[wasm_bindgen]
impl ProcessedFile {
    #[wasm_bindgen]
    pub fn meta(&self) -> JsValue {
        serde_wasm_bindgen::to_value(&self.meta).expect("should serialize ProcessedFileMeta")
    }

    /// Raw un-windowed samples of the frame (row-major, `rows * cols`),
    /// returned to JS as a `Uint16Array`. Signed samples arrive shifted by
    /// `SIGNED_STORAGE_OFFSET`, exactly like the single-threaded volume
    /// assembly does, so both loading paths produce identical volumes.
    #[wasm_bindgen]
    pub fn pixels(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.pixels)
    }
}

/// The decode error surfaced to workers as a plain message.
#[derive(Debug)]
pub(crate) enum DecodeError {
    PixelData(dicom_pixeldata::Error),
    MissingSeriesInstanceUid,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PixelData(error) => write!(f, "pixel data processing error: {error}"),
            Self::MissingSeriesInstanceUid => {
                write!(f, "file is missing its SeriesInstanceUID")
            }
        }
    }
}

impl From<dicom_pixeldata::Error> for DecodeError {
    fn from(error: dicom_pixeldata::Error) -> Self {
        Self::PixelData(error)
    }
}

pub(crate) fn decode_dicom_object(
    dicom_object: &FileDicomObject<InMemDicomObject>,
) -> Result<ProcessedFile, DecodeError> {
    let pixel_data = dicom_object.decode_pixel_data()?;
    // `Identity` keeps the stored values (after modality rescale) instead
    // of applying the file's window level or a per-file min-max stretch,
    // so pool-decoded frames are identical to the ones the single-
    // threaded `VolumeLoader` path produces.
    let options = ConvertOptions::new().with_voi_lut(VoiLutOption::Identity);

    let signed = dicom_object
        .element(tags::PIXEL_REPRESENTATION)
        .ok()
        .and_then(|element| element.to_int::<u16>().ok())
        .is_some_and(|representation| representation == 1);

    // Mirrors `dicom_volume::volume_loader::decode_image`: signed samples
    // are decoded as i32 and shifted into u16 space, unsigned ones are
    // taken as-is; multi-frame files contribute their first frame.
    let frame = if signed {
        pixel_data
            .to_ndarray_with_options::<i32>(&options)?
            .slice_move(s![0, .., .., 0])
            .mapv(|value: i32| (value.clamp(-SIGNED_STORAGE_OFFSET, 32767) + SIGNED_STORAGE_OFFSET) as u16)
    } else {
        pixel_data
            .to_ndarray_with_options::<u16>(&options)?
            .slice_move(s![0, .., .., 0])
    };
    let (rows, cols) = frame.dim();

    let meta = extract_meta(dicom_object, rows as u32, cols as u32, signed)?;
    Ok(ProcessedFile {
        meta,
        pixels: frame.into_iter().collect(),
    })
}

fn extract_meta(
    dicom_object: &FileDicomObject<InMemDicomObject>,
    rows: u32,
    cols: u32,
    signed: bool,
) -> Result<ProcessedFileMeta, DecodeError> {
    let series_instance_uid = dicom_object
        .element(tags::SERIES_INSTANCE_UID)
        .ok()
        .and_then(|element| element.to_str().ok())
        .map(|uid| uid.trim().to_string())
        .ok_or(DecodeError::MissingSeriesInstanceUid)?;

    Ok(ProcessedFileMeta {
        rows,
        cols,
        series_instance_uid,
        acquisition_number: dicom_object
            .element(tags::ACQUISITION_NUMBER)
            .ok()
            .and_then(|element| element.to_int().ok()),
        image_position_patient: optional_f32_array::<3>(dicom_object, tags::IMAGE_POSITION_PATIENT),
        image_orientation_patient: optional_f32_array::<6>(
            dicom_object,
            tags::IMAGE_ORIENTATION_PATIENT,
        ),
        pixel_spacing: dicom_object
            .element(tags::PIXEL_SPACING)
            .ok()
            .and_then(|element| element.to_multi_float32().ok())
            .and_then(|values| {
                (values.len() == 2).then(|| (values[0], values[1]))
            }),
        slice_thickness: dicom_object
            .element(tags::SLICE_THICKNESS)
            .ok()
            .and_then(|element| element.to_float32().ok()),
        signed,
        default_window: default_window(dicom_object),
        instance_number: dicom_object
            .element(tags::INSTANCE_NUMBER)
            .ok()
            .and_then(|element| element.to_int::<i32>().ok()),
        patient_id: string_element_or(dicom_object, tags::PATIENT_ID, UNKNOWN_PATIENT_ID),
        study_instance_uid: string_element_or(
            dicom_object,
            tags::STUDY_INSTANCE_UID,
            UNKNOWN_STUDY_INSTANCE_UID,
        ),
        study_description: optional_string_element(dicom_object, tags::STUDY_DESCRIPTION),
        series_number: dicom_object
            .element(tags::SERIES_NUMBER)
            .ok()
            .and_then(|element| element.to_int::<u16>().ok()),
        series_description: optional_string_element(dicom_object, tags::SERIES_DESCRIPTION),
        series_date: dicom_object
            .element(tags::SERIES_DATE)
            .ok()
            .and_then(|element| element.to_date().ok())
            .map(|date| date.to_string()),
        series_time: dicom_object
            .element(tags::SERIES_TIME)
            .ok()
            .and_then(|element| element.to_time().ok())
            .map(|time| time.to_string()),
        modality: optional_string_element(dicom_object, tags::MODALITY),
        body_part_examined: optional_string_element(dicom_object, tags::BODY_PART_EXAMINED),
        sop_instance_uid: string_element_or(dicom_object, tags::SOP_INSTANCE_UID, UNKNOWN_SOP_INSTANCE_UID),
        table_position: dicom_object
            .element(tags::TABLE_POSITION)
            .ok()
            .and_then(|element| element.to_float32().ok()),
    })
}

/// The default VOI window `(center, width)` this file declares, from the
/// first value of `WindowCenter`/`WindowWidth`. `None` when absent.
fn default_window(
    dicom_object: &FileDicomObject<InMemDicomObject>,
) -> Option<(f32, f32)> {
    let center = dicom_object
        .element(tags::WINDOW_CENTER)
        .ok()?
        .to_multi_float32()
        .ok()?;
    let width = dicom_object
        .element(tags::WINDOW_WIDTH)
        .ok()?
        .to_multi_float32()
        .ok()?;
    Some((*center.first()?, *width.first()?))
}

/// Reads a multi-value float element as a fixed-size array, `None` when
/// the element is missing or does not carry exactly `N` values.
fn optional_f32_array<const N: usize>(
    dicom_object: &FileDicomObject<InMemDicomObject>,
    tag: dicom_core::Tag,
) -> Option<[f32; N]> {
    let values = dicom_object
        .element(tag)
        .ok()?
        .to_multi_float32()
        .ok()?;
    if values.len() != N {
        return None;
    }
    let mut array = [0.0f32; N];
    array.copy_from_slice(&values);
    Some(array)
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
