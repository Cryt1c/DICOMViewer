use std::collections::BTreeMap;

use dicom_dictionary_std::tags;
use dicom_hierarchy::DicomHierarchy;
use dicom_object::{FileDicomObject, InMemDicomObject};
use dicom_volume::{enums::SortBy, volume::Volume, volume_loader::VolumeLoader};
use image_repository::{ImageRepository, SeriesGeometry, SeriesInfo};
use js_sys::{Object, Reflect, Uint8Array, Uint16Array};
use processing::ProcessedFileMeta;
use serde::Serialize;
use wasm_bindgen::prelude::*;

mod dicom_hierarchy;
mod image_repository;
mod processing;

#[cfg(test)]
mod repro_tests {
    use crate::image_repository::{ImageRepository, StagedFrame};
    use crate::processing::decode_dicom_object;

    /// Reproduces the worker-pool pipeline natively: parse + decode every
    /// file of a directory, stage the frames one by one, then finish and
    /// dump the resulting volumes.
    ///
    /// Run with: DICOM_REPRO_DIR=/path/to/series cargo test --lib repro -- --nocapture
    #[test]
    fn repro_series_assembly() {
        let dir = match std::env::var("DICOM_REPRO_DIR") {
            Ok(dir) => dir,
            Err(_) => {
                eprintln!("skipping: DICOM_REPRO_DIR is not set");
                return;
            }
        };
        let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dcm"))
            })
            .collect();
        paths.sort();
        assert!(!paths.is_empty(), "no .dcm files in {dir}");

        let mut repo = ImageRepository::new();
        for path in &paths {
            let bytes = std::fs::read(path).unwrap();
            let cursor = std::io::Cursor::new(&bytes[..]);
            let dicom_object = dicom_object::from_reader(cursor).unwrap();
            let (meta, pixels) = decode_dicom_object(&dicom_object)
                .unwrap()
                .parts();
            repo.add_frame(
                &meta.series_instance_uid,
                StagedFrame::from_meta(&meta, pixels),
            );
        }

        let total = repo.finish_staging();
        println!("finish: staged={total}");
        for (key, slice_count) in repo.debug_volumes() {
            let info = repo.get_series_info(&key).unwrap();
            println!(
                "volume {key}: slices={slice_count} rows={} cols={} \
                 row_spacing={:.3} col_spacing={:.3} thickness={:.3} \
                 origin={:?} slice_spacing={:.3} min={} max={} signed={}",
                info.rows,
                info.cols,
                info.row_spacing,
                info.col_spacing,
                info.slice_thickness,
                info.origin,
                info.slice_spacing,
                info.min_value,
                info.max_value,
                info.signed
            );
        }
    }
}

const ACQUISITION_KEY_SEPARATOR: &str = "_acq_";
const UNKNOWN_ACQUISITION_KEY: &str = "Unknown";

pub(crate) fn acquisition_key(acquisition_number: Option<u16>) -> String {
    acquisition_number
        .map(|acquisition_number| acquisition_number.to_string())
        .unwrap_or_else(|| UNKNOWN_ACQUISITION_KEY.to_string())
}

/// Frame geometry of one volume group, extracted from its DICOM objects.
///
/// The Cornerstone3D metadata provider needs the real orientation cosines
/// and the position of the first slice; hardcoding axial identity would
/// mislabel every non-axial acquisition (e.g. a sagittal localizer).
/// `slice_spacing` is measured from consecutive `ImagePositionPatient`
/// values, because `SliceThickness` is the thickness of one slice, not
/// the distance to the next one.
fn series_geometry(
    objects: &[FileDicomObject<InMemDicomObject>],
    fallback_spacing: f32,
) -> SeriesGeometry {
    // Row/column direction cosines from the first object declaring them,
    // identity (standard axial) otherwise.
    let orientation: [f32; 6] = objects
        .iter()
        .find_map(|object| {
            let values = object
                .element(tags::IMAGE_ORIENTATION_PATIENT)
                .ok()?
                .to_multi_float32()
                .ok()?;
            (values.len() == 6).then(|| {
                [
                    values[0],
                    values[1],
                    values[2],
                    values[3],
                    values[4],
                    values[5],
                ]
            })
        })
        .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    // Slice positions ascending along z: the volume stores them
    // descending, and `get_slice` inverts the index, so the slice served
    // at index 0 is the feet-most one (smallest z).
    let mut positions: Vec<[f32; 3]> = objects
        .iter()
        .filter_map(|object| {
            let values = object
                .element(tags::IMAGE_POSITION_PATIENT)
                .ok()?
                .to_multi_float32()
                .ok()?;
            (values.len() == 3).then(|| [values[0], values[1], values[2]])
        })
        .collect();
    positions.sort_by(|a, b| a[2].total_cmp(&b[2]));

    let origin = positions.first().copied().unwrap_or([0.0, 0.0, 0.0]);
    let slice_spacing = measured_spacing(&positions).unwrap_or(fallback_spacing);

    SeriesGeometry {
        orientation,
        origin,
        slice_spacing,
    }
}

/// Mean distance between consecutive slice positions. `None` when there
/// are fewer than two distinct positions (e.g. a single-slice series or a
/// non-axial acquisition whose z does not vary).
fn measured_spacing(positions: &[[f32; 3]]) -> Option<f32> {
    let mut sum = 0.0;
    let mut count = 0;
    for pair in positions.windows(2) {
        let delta = (pair[1][2] - pair[0][2]).abs();
        if delta > f32::EPSILON {
            sum += delta;
            count += 1;
        }
    }
    (count > 0).then(|| sum / count as f32)
}

/// WASM-side DICOM parser and volume store.
///
/// Rendering used to live here as well (CPU interpolation and a WebGPU 3D
/// texture path drawing to a 2D canvas). It now lives in Cornerstone3D on
/// the Angular side: this library only parses DICOM files, assembles one 3D
/// [`Volume`] per series (or acquisition group) and serves raw, un-windowed
/// `u16` slice data plus geometry to JS. All exports are synchronous, so
/// JS never has to serialize calls to avoid overlapping WASM borrows.
///
/// Files reach the store through two paths that produce identical
/// volumes: `read_files` parses and assembles everything in one call
/// (single-threaded baseline), while the worker pool hands over
/// per-file results from `parse_file`/`decode` via
/// `begin_read`/`add_processed_file`/`finish_read`.
#[wasm_bindgen]
struct DicomViewer {
    metadata: MetaData,
    dicom_hierarchy: DicomHierarchy,
    #[wasm_bindgen(skip)]
    image_repository: ImageRepository,
}

/// Snapshot of the viewer state, serialized to a plain JS object for the UI.
///
/// Keeping it a plain serializable struct (instead of a `#[wasm_bindgen]`
/// type) means JS reads fields instead of calling wasm getters, and the value
/// is a detached copy - JS can hold on to it without keeping Rust borrowed.
///
/// `current_index` and the MPR orientation were dropped: slice position and
/// orientation are Cornerstone3D viewport state now, not WASM state.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MetaData {
    pub total: usize,
    pub series_total: usize,
    pub current_series_instance_uid: Option<String>,
}

impl MetaData {
    fn new() -> Self {
        Self {
            total: 0,
            series_total: 0,
            current_series_instance_uid: None,
        }
    }

    fn to_js(&self) -> JsValue {
        to_js(self)
    }
}

/// Serializes a plain Rust struct into a JS object. `None` becomes `null`
/// (instead of the serde-wasm-bindgen default of `undefined`) so the
/// TypeScript interfaces can use `| null`.
fn to_js<T: Serialize>(value: &T) -> JsValue {
    let serializer = serde_wasm_bindgen::Serializer::new().serialize_missing_as_null(true);
    value
        .serialize(&serializer)
        .expect("value should be serializable")
}

/// Offset applied to signed samples (CT Hounsfield units) so they fit the
/// volume's u16 element type. True HU values are volume values minus this
/// offset; it matches `dicom_volume::volume_loader`.
pub const SIGNED_STORAGE_OFFSET: i32 = 32768;

/// Geometry of one series volume, as consumed by the Cornerstone3D
/// metadata provider on the Angular side.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SeriesInfoJs {
    slice_count: usize,
    rows: usize,
    cols: usize,
    row_spacing: f32,
    col_spacing: f32,
    slice_thickness: f32,
    /// Row/column direction cosines (`ImageOrientationPatient`).
    orientation: [f32; 6],
    /// Position of the slice served at index 0 (`ImagePositionPatient`).
    origin: [f32; 3],
    /// Measured distance between slices along the slice normal, mm.
    slice_spacing: f32,
    min_value: u16,
    max_value: u16,
    signed: bool,
    default_window: Option<(f32, f32)>,
}

impl From<SeriesInfo> for SeriesInfoJs {
    fn from(info: SeriesInfo) -> Self {
        Self {
            slice_count: info.slice_count,
            rows: info.rows,
            cols: info.cols,
            row_spacing: info.row_spacing,
            col_spacing: info.col_spacing,
            slice_thickness: info.slice_thickness,
            orientation: info.orientation,
            origin: info.origin,
            slice_spacing: info.slice_spacing,
            min_value: info.min_value,
            max_value: info.max_value,
            signed: info.signed,
            default_window: info.default_window,
        }
    }
}

#[wasm_bindgen]
impl DicomViewer {
    #[wasm_bindgen]
    pub fn new() -> Self {
        console_error_panic_hook::set_once();

        let mut builder = tracing_wasm::WASMLayerConfigBuilder::new();
        #[cfg(debug_assertions)]
        builder.set_max_level(tracing::Level::DEBUG);
        #[cfg(not(debug_assertions))]
        builder.set_max_level(tracing::Level::INFO);
        let config = builder.build();
        tracing_wasm::set_as_global_default_with_config(config);

        Self {
            metadata: MetaData::new(),
            dicom_hierarchy: DicomHierarchy::new(),
            image_repository: ImageRepository::new(),
        }
    }

    /// Parses all files, groups them per series (and acquisition number),
    /// and assembles one sorted 3D volume per group.
    ///
    /// Single-threaded baseline for the worker pool: both paths stage the
    /// same frames and apply the same assembly rules.
    #[wasm_bindgen]
    pub fn read_files(&mut self, files: Vec<Uint8Array>) -> Result<(), JsError> {
        self.metadata = MetaData::new();
        self.dicom_hierarchy = DicomHierarchy::new();
        self.image_repository = ImageRepository::new();

        let mut dicom_objects: BTreeMap<String, Vec<FileDicomObject<InMemDicomObject>>> =
            BTreeMap::new();
        let mut total = 0;
        files
            .iter()
            .map(|uint8_array| {
                let bytes: Vec<u8> = uint8_array.to_vec();
                let cursor = std::io::Cursor::new(bytes);
                let dicom_object =
                    dicom_object::from_reader(cursor).map_err(|e| JsError::new(&e.to_string()))?;

                self.dicom_hierarchy
                    .add_processed(&ProcessedFileMeta::hierarchy_only(&dicom_object));
                let series_instance_uid = dicom_object
                    .element(tags::SERIES_INSTANCE_UID)
                    .ok()
                    .and_then(|element| element.to_str().ok())
                    .map(|uid| uid.trim().to_string())
                    .ok_or_else(|| {
                        JsError::new("a file is missing its SeriesInstanceUID")
                    })?;

                dicom_objects
                    .entry(series_instance_uid)
                    .or_insert_with(Vec::new)
                    .push(dicom_object);
                total += 1;

                Ok(())
            })
            .collect::<Result<(), JsError>>()?;
        let mut volumes: BTreeMap<String, Volume> = BTreeMap::new();
        let mut geometries: BTreeMap<String, SeriesGeometry> = BTreeMap::new();
        for (series_instance_uid, objects) in dicom_objects {
            // Prefer sorting by ImagePositionPatient, but a series without
            // it (e.g. some ultrasounds or localizers) cannot be sorted
            // that way at all - its slices would be filtered out - so fall
            // back to InstanceNumber.
            let sort_by = if objects
                .iter()
                .any(|object| object.element(tags::IMAGE_POSITION_PATIENT).is_ok())
            {
                SortBy::ImagePositionPatient
            } else {
                SortBy::InstanceNumber
            };

            let mut acquisitions: BTreeMap<Option<u16>, Vec<_>> = BTreeMap::new();
            for object in objects {
                let acquisition_number = object
                    .element(tags::ACQUISITION_NUMBER)
                    .ok()
                    .and_then(|element| element.to_int::<u16>().ok());
                acquisitions
                    .entry(acquisition_number)
                    .or_default()
                    .push(object);
            }

            if acquisitions.len() > 1 {
                for (acquisition_number, objects) in acquisitions {
                    match VolumeLoader::load_from_dicom_objects(&objects, sort_by) {
                        Ok(volume) => {
                            let key = format!(
                                "{}{}{}",
                                series_instance_uid,
                                ACQUISITION_KEY_SEPARATOR,
                                acquisition_key(acquisition_number)
                            );
                            let geometry =
                                series_geometry(&objects, volume.spacing.2);
                            volumes.insert(key.clone(), volume);
                            geometries.insert(key, geometry);
                        }
                        Err(error) => {
                            tracing::warn!(
                                "skipping acquisition {} of series {}: {}",
                                acquisition_key(acquisition_number),
                                series_instance_uid,
                                error
                            );
                        }
                    }
                }
            } else if let Some(objects) = acquisitions.into_values().next() {
                match VolumeLoader::load_from_dicom_objects(&objects, sort_by) {
                    Ok(volume) => {
                        let geometry = series_geometry(&objects, volume.spacing.2);
                        volumes.insert(series_instance_uid.clone(), volume);
                        geometries.insert(series_instance_uid, geometry);
                    }
                    Err(error) => {
                        tracing::warn!(
                            "skipping series {}: {}",
                            series_instance_uid,
                            error
                        );
                    }
                }
            }
        }

        let Some((first_series_instance_uid, _)) = volumes.first_key_value() else {
            return Err(JsError::new(
                "no DICOM series could be assembled into a volume \
                 (no decodable pixel data, or inconsistent dimensions)",
            ));
        };
        let first_series_instance_uid = first_series_instance_uid.clone();
        self.image_repository.add_volumes(volumes, geometries);

        self.metadata.current_series_instance_uid = Some(first_series_instance_uid.clone());
        self.metadata.series_total = self.image_repository.slice_count(&first_series_instance_uid);
        self.metadata.total = total;
        Ok(())
    }

    /// Starts a worker-pool load: resets hierarchy, repository and
    /// metadata so `add_processed_file` can stream results in.
    #[wasm_bindgen]
    pub fn begin_read(&mut self) {
        self.metadata = MetaData::new();
        self.dicom_hierarchy = DicomHierarchy::new();
        self.image_repository = ImageRepository::new();
    }

    /// Stages one worker-decoded frame (see `processing::parse_file`) and
    /// adds its hierarchy entry.
    #[wasm_bindgen]
    pub fn add_processed_file(&mut self, meta: JsValue, pixels: Vec<u16>) -> Result<(), JsError> {
        let meta: ProcessedFileMeta =
            serde_wasm_bindgen::from_value(meta).map_err(|e| JsError::new(&e.to_string()))?;
        self.dicom_hierarchy.add_processed(&meta);
        self.image_repository.add_frame(
            &meta.series_instance_uid,
            image_repository::StagedFrame::from_meta(&meta, pixels),
        );
        Ok(())
    }

    /// Assembles all staged frames into volumes and refreshes the
    /// metadata snapshot, mirroring what `read_files` does in one call.
    #[wasm_bindgen]
    pub fn finish_read(&mut self) -> Result<(), JsError> {
        let total = self.image_repository.finish_staging();

        // Keep the user's selection (they may have browsed the tree while
        // the progressive load was running); only fall back to the
        // preferred series when none is selected or the selected volume
        // did not survive the final assembly.
        let keep_current = self
            .metadata
            .current_series_instance_uid
            .as_deref()
            .is_some_and(|current| self.image_repository.slice_count(current) > 0);
        if !keep_current {
            let Some(first_series_instance_uid) =
                self.image_repository.first_series_key()
            else {
                return Err(JsError::new(
                    "no DICOM series could be assembled into a volume \
                     (no decodable pixel data, or inconsistent dimensions)",
                ));
            };
            self.metadata.current_series_instance_uid =
                Some(first_series_instance_uid.clone());
            self.metadata.series_total =
                self.image_repository.slice_count(&first_series_instance_uid);
        } else if let Some(current) = self.metadata.current_series_instance_uid.clone() {
            self.metadata.series_total = self.image_repository.slice_count(&current);
        }
        self.metadata.total = total;
        Ok(())
    }

    #[wasm_bindgen]
    pub fn get_metadata(&self) -> JsValue {
        self.metadata.to_js()
    }

    #[wasm_bindgen]
    pub fn get_dicom_hierarchy(&self) -> JsValue {
        serde_wasm_bindgen::to_value(&self.dicom_hierarchy).unwrap()
    }

    /// Selects the series to display. Cornerstone3D fetches the volume for
    /// it via `get_series_info`/`get_slice`; no rendering happens here.
    #[wasm_bindgen]
    pub fn set_current_series_instance_uid(&mut self, series_instance_uid: String) -> JsValue {
        self.metadata.current_series_instance_uid = Some(series_instance_uid.clone());
        self.metadata.series_total = self.image_repository.slice_count(&series_instance_uid);
        self.metadata.to_js()
    }

    /// Geometry of one series volume (dimensions and spacing in mm).
    #[wasm_bindgen]
    pub fn get_series_info(&mut self, series_instance_uid: String) -> Result<JsValue, JsError> {
        let Some(info) = self.image_repository.get_series_info(&series_instance_uid) else {
            return Err(JsError::new(&format!(
                "unknown series: {series_instance_uid}"
            )));
        };
        Ok(to_js(&SeriesInfoJs::from(info)))
    }

    /// Raw pixel data of one axial slice, handed to JS as a `Uint16Array`
    /// in a plain object together with its dimensions.
    ///
    /// The pixels are the raw stored values as assembled into the volume -
    /// no windowing, no `Luma` to RGBA expansion - so Cornerstone3D can
    /// apply its own VOI LUT and window/level on the full bit depth.
    #[wasm_bindgen]
    pub fn get_slice(
        &self,
        series_instance_uid: String,
        index: usize,
    ) -> Result<JsValue, JsError> {
        let Some(slice) = self
            .image_repository
            .get_axial_slice(&series_instance_uid, index)
        else {
            return Err(JsError::new(&format!(
                "no slice {index} in series {series_instance_uid}"
            )));
        };

        let object = Object::new();
        let js_error = |value: JsValue| JsError::new(&value.as_string().unwrap_or_default());
        Reflect::set(&object, &"data".into(), &Uint16Array::from(&slice.data[..]))
            .map_err(js_error)?;
        Reflect::set(&object, &"rows".into(), &JsValue::from(slice.rows as u32))
            .map_err(js_error)?;
        Reflect::set(&object, &"cols".into(), &JsValue::from(slice.cols as u32))
            .map_err(js_error)?;
        Ok(object.into())
    }
}
