use ndarray::{s, Array3, ArrayView2};
use rayon::prelude::*;
use std::collections::BTreeMap;
use tracing::warn;

use crate::processing::ProcessedFileMeta;

/// One assembled series volume: raw decoded samples plus the geometry
/// metadata consumers need to interpret them.
pub struct Volume {
    /// Voxel data in `(slice, row, col)` order, row-major within each
    /// slice, with decoded, modality-rescaled samples (see
    /// [`signed`](Self::signed) for the signed-value encoding).
    pub data: Array3<u16>,
    /// Voxel spacing `(row, col, slice)` in millimeters.
    pub spacing: (f32, f32, f32),
    /// Whether the samples were stored signed (`PixelRepresentation` = 1).
    ///
    /// Signed samples (CT Hounsfield units) are stored in `data` shifted by
    /// +32768 so they fit the u16 element type: true HU values are the
    /// volume values minus 32768. Consumers need this flag to know whether
    /// that offset (and standard CT window presets) applies.
    pub signed: bool,
    /// Default VOI window `(center, width)` from the DICOM
    /// `WindowCenter`/`WindowWidth` attributes, in rescaled value units
    /// (HU for CT). `None` when the series declares no window.
    pub default_window: Option<(f32, f32)>,
}

impl Volume {
    /// Creates a volume from raw data.
    ///
    /// `spacing` is `(row, col, slice)` in millimeters, read from
    /// `PixelSpacing` and `SliceThickness` of the assembled frames.
    pub fn new(data: Array3<u16>, spacing: (f32, f32, f32)) -> Self {
        Self {
            data,
            spacing,
            signed: false,
            default_window: None,
        }
    }

    /// `(slice_count, rows, cols)`.
    pub fn dim(&self) -> (usize, usize, usize) {
        self.data.dim()
    }

    pub fn data(&self) -> &Array3<u16> {
        &self.data
    }
}

/// Holds one assembled [`Volume`] per series (or per acquisition group,
/// keyed `"{seriesUid}_acq_{n}"`).
///
/// Cornerstone3D takes over rendering and MPR slicing on the GPU, so the
/// repository no longer renders anything - it only hands raw, un-windowed
/// `u16` slice data to JS through `DicomViewer::get_slice`.
///
/// Frames decoded in workers arrive one by one and are staged until
/// `finish_staging` sorts and assembles them into volumes.
pub struct ImageRepository {
    volumes: BTreeMap<String, VolumeEntry>,
    geometries: BTreeMap<String, SeriesGeometry>,
    /// Frames decoded by the worker pool, keyed by `SeriesInstanceUID`,
    /// awaiting volume assembly.
    staged: BTreeMap<String, Vec<StagedFrame>>,
}

/// One assembled series volume plus lazily computed global min/max.
///
/// The min/max feed the default window/level Cornerstone3D starts with, so
/// it is computed once per series on first request and cached afterwards.
struct VolumeEntry {
    volume: Volume,
    min_max: Option<(u16, u16)>,
}

/// Raw pixel data of one axial slice, ready to be handed to JS.
///
/// `rows`/`cols` follow the DICOM convention (rows = height, cols = width)
/// and `data` is row-major with `rows * cols` samples.
pub struct RawSlice {
    pub data: Vec<u16>,
    pub rows: usize,
    pub cols: usize,
}

/// Frame geometry of one series volume, taken from its DICOM objects.
///
/// `origin` is the `ImagePositionPatient` of the slice served at index 0
/// (feet-to-head order, i.e. the smallest z after the volume's descending
/// sort), and `slice_spacing` the measured distance between consecutive
/// slice positions - as opposed to `SliceThickness`, which is the thickness
/// of one slice, not the distance to the next one.
#[derive(Clone)]
pub struct SeriesGeometry {
    /// Row/column direction cosines (`ImageOrientationPatient`).
    pub orientation: [f32; 6],
    /// Position of the slice at index 0 (`ImagePositionPatient`).
    pub origin: [f32; 3],
    /// Measured distance between slices along the slice normal, mm.
    pub slice_spacing: f32,
}

/// Geometry of one series volume.
///
/// Spacing follows the DICOM convention: `row_spacing` is the distance
/// between rows (vertical, mm), `col_spacing` between columns (horizontal,
/// mm) and `slice_thickness` the thickness of one slice.
pub struct SeriesInfo {
    pub slice_count: usize,
    pub rows: usize,
    pub cols: usize,
    pub row_spacing: f32,
    pub col_spacing: f32,
    pub slice_thickness: f32,
    /// Row/column direction cosines (`ImageOrientationPatient`).
    pub orientation: [f32; 6],
    /// Position of the slice served at index 0 (`ImagePositionPatient`).
    pub origin: [f32; 3],
    /// Measured distance between slices along the slice normal, mm.
    pub slice_spacing: f32,
    pub min_value: u16,
    pub max_value: u16,
    /// Whether the samples are stored signed (CT Hounsfield units). Signed
    /// volumes hold their values shifted by `SIGNED_STORAGE_OFFSET` so they
    /// fit the u16 element type.
    pub signed: bool,
    /// Default VOI window `(center, width)` declared by the series, in
    /// rescaled value units (HU for CT); `None` when it declares none.
    pub default_window: Option<(f32, f32)>,
}

/// One worker-decoded frame awaiting volume assembly.
pub struct StagedFrame {
    pub acquisition_number: Option<u16>,
    /// `ImagePositionPatient` of the frame, mm.
    pub image_position_patient: Option<[f32; 3]>,
    /// Row/column direction cosines (`ImageOrientationPatient`).
    pub image_orientation_patient: Option<[f32; 6]>,
    pub instance_number: Option<i32>,
    pub rows: u32,
    pub cols: u32,
    /// `PixelSpacing` as `(row_spacing, col_spacing)`, mm.
    pub pixel_spacing: Option<(f32, f32)>,
    pub slice_thickness: Option<f32>,
    /// Whether this frame's samples are stored signed.
    pub signed: bool,
    /// Default VOI window `(center, width)` declared by this file.
    pub default_window: Option<(f32, f32)>,
    /// Raw un-windowed samples, row-major, `rows * cols`.
    pub pixels: Vec<u16>,
}

impl StagedFrame {
    pub fn from_meta(meta: &ProcessedFileMeta, pixels: Vec<u16>) -> Self {
        Self {
            acquisition_number: meta.acquisition_number,
            image_position_patient: meta.image_position_patient,
            image_orientation_patient: meta.image_orientation_patient,
            instance_number: meta.instance_number,
            rows: meta.rows,
            cols: meta.cols,
            pixel_spacing: meta.pixel_spacing,
            slice_thickness: meta.slice_thickness,
            signed: meta.signed,
            default_window: meta.default_window,
            pixels,
        }
    }
}

impl ImageRepository {
    pub fn new() -> Self {
        Self {
            volumes: BTreeMap::new(),
            geometries: BTreeMap::new(),
            staged: BTreeMap::new(),
        }
    }

    /// Volume keys with their slice counts (debugging/tests only).
    #[cfg(test)]
    pub(crate) fn debug_volumes(&self) -> Vec<(String, usize)> {
        self.volumes
            .iter()
            .map(|(key, entry)| (key.clone(), entry.volume.dim().0))
            .collect()
    }

    /// Stages one worker-decoded frame for later assembly.
    pub fn add_frame(&mut self, series_instance_uid: &str, frame: StagedFrame) {
        self.staged
            .entry(series_instance_uid.to_string())
            .or_default()
            .push(frame);
    }

    /// Assembles all staged frames into volumes: sort by
    /// `ImagePositionPatient` (descending z) when any frame declares it,
    /// by `InstanceNumber` otherwise (frames without the chosen tag are
    /// dropped); group by acquisition number; skip groups with
    /// inconsistent dimensions or missing spacing. Returns the number of
    /// staged frames.
    ///
    /// Volumes assembled by earlier `progress_staging` passes are
    /// discarded: the complete frame set replaces every partial volume.
    pub fn finish_staging(&mut self) -> usize {
        let staged = std::mem::take(&mut self.staged);
        self.volumes.clear();
        self.geometries.clear();

        let mut total = 0;
        for (series_instance_uid, frames) in &staged {
            total += frames.len();
            let (volumes, geometries) = assemble_series(series_instance_uid, frames);
            self.volumes.extend(volumes);
            self.geometries.extend(geometries);
        }

        total
    }

    /// First stored series key (BTreeMap order), `None` when no volume
    /// could be assembled.
    ///
    /// Multi-acquisition series store their groups under
    /// `"{uid}_acq_{n}"` keys; the first one is usually a single-slice
    /// scout rather than the diagnostic stack, so the preferred key is the
    /// volume with the most slices.
    pub fn first_series_key(&self) -> Option<String> {
        self.volumes
            .iter()
            .max_by_key(|(_, entry)| entry.volume.dim().0)
            .map(|(key, _)| key.clone())
            .or_else(|| self.volumes.keys().next().cloned())
    }

    fn volume(&self, series_key: &str) -> Option<&Volume> {
        self.volumes.get(series_key).map(|entry| &entry.volume)
    }

    fn min_max(&mut self, series_key: &str) -> Option<(u16, u16)> {
        let entry = self.volumes.get_mut(series_key)?;
        if entry.min_max.is_none() {
            entry.min_max = Some(
                entry
                    .volume
                    .data()
                    .par_iter()
                    .fold(|| (u16::MAX, u16::MIN), |acc, &v| {
                        (acc.0.min(v), acc.1.max(v))
                    })
                    .reduce(|| (u16::MAX, u16::MIN), |a, b| {
                        (a.0.min(b.0), a.1.max(b.1))
                    }),
            );
        }
        entry.min_max
    }

    /// Number of axial slices of the given series (0 if unknown).
    pub fn slice_count(&self, series_key: &str) -> usize {
        self.volume(series_key)
            .map(|volume| volume.dim().0)
            .unwrap_or(0)
    }

    pub fn get_series_info(&mut self, series_key: &str) -> Option<SeriesInfo> {
        let (slice_count, rows, cols, row_spacing, col_spacing, mut slice_thickness, signed) = {
            let volume = self.volume(series_key)?;
            let (slice_count, rows, cols) = volume.dim();
            let (row_spacing, col_spacing, slice_thickness) = volume.spacing;
            (
                slice_count,
                rows,
                cols,
                row_spacing,
                col_spacing,
                slice_thickness,
                volume.signed,
            )
        };
        if slice_count == 1 {
            // A single-slice volume has no measurable depth, and its
            // declared `SliceThickness` is often meaningless (localizers
            // declaring hundreds of mm). Advertise the in-plane extent
            // instead, so the orthogonal MPR views show the slice at a
            // visible width rather than a ~1px strip.
            slice_thickness =
                (rows as f32 * row_spacing).max(cols as f32 * col_spacing);
        }
        let (min_value, max_value) = self.min_max(series_key)?;
        let default_window = self
            .volume(series_key)
            .and_then(|volume| volume.default_window);
        let geometry = self
            .geometries
            .get(series_key)
            .cloned()
            .unwrap_or(SeriesGeometry {
                orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                origin: [0.0, 0.0, 0.0],
                slice_spacing: slice_thickness,
            });
        let slice_spacing = if geometry.slice_spacing.is_finite() && geometry.slice_spacing > 0.0 {
            geometry.slice_spacing
        } else {
            slice_thickness
        };
        Some(SeriesInfo {
            slice_count,
            rows,
            cols,
            row_spacing,
            col_spacing,
            slice_thickness,
            orientation: geometry.orientation,
            origin: geometry.origin,
            slice_spacing,
            min_value,
            max_value,
            signed,
            default_window,
        })
    }

    /// Returns the raw pixels of axial slice `index` (0-based, ordered
    /// feet-to-head like the assembled volume).
    ///
    /// Slices are stored in the volume sorted by `ImagePositionPatient` in
    /// descending order, so the index is inverted to hand Cornerstone3D a
    /// series whose `ImagePositionPatient` z-coordinate increases with the
    /// image index - as its volume loader expects.
    pub fn get_axial_slice(&self, series_key: &str, index: usize) -> Option<RawSlice> {
        let volume = self.volume(series_key)?;
        let (slice_count, ..) = volume.dim();
        if index >= slice_count {
            return None;
        }
        let axial_index = slice_count - 1 - index;

        let slice = volume.data().slice(s![axial_index, .., ..]);
        let (rows, cols) = slice.dim();
        let data = slice.iter().copied().collect();
        Some(RawSlice { data, rows, cols })
    }
}

/// Assembles one series' staged frames into volumes (one per acquisition
/// group, or one for the whole series when all frames share an
/// acquisition number): drop frames whose pixel buffer does not match
/// their declared dimensions, sort by `ImagePositionPatient` (descending
/// z) when any frame declares it, by `InstanceNumber` otherwise, and skip
/// groups with inconsistent dimensions or missing spacing.
fn assemble_series(
    series_instance_uid: &str,
    frames: &[StagedFrame],
) -> (
    BTreeMap<String, VolumeEntry>,
    BTreeMap<String, SeriesGeometry>,
) {
    let mut volumes = BTreeMap::new();
    let mut geometries = BTreeMap::new();

    // Frames whose pixel buffer does not match their declared dimensions
    // would corrupt the assembled volume.
    let valid: Vec<&StagedFrame> = frames
        .iter()
        .filter(|frame| {
            let expected = frame.rows as usize * frame.cols as usize;
            frame.rows > 0 && frame.cols > 0 && frame.pixels.len() == expected
        })
        .collect();
    if valid.is_empty() {
        warn!("skipping series {series_instance_uid}: no decodable frames");
        return (volumes, geometries);
    }

    let sort_by_position = valid
        .iter()
        .any(|frame| frame.image_position_patient.is_some());

    let mut acquisitions: BTreeMap<Option<u16>, Vec<&StagedFrame>> = BTreeMap::new();
    for frame in valid {
        acquisitions
            .entry(frame.acquisition_number)
            .or_default()
            .push(frame);
    }
    let multiple_acquisitions = acquisitions.len() > 1;

    for (acquisition_number, group) in acquisitions {
        let key = if multiple_acquisitions {
            // Must match the TS tree (`${seriesKey}_acq_${acq}`) exactly,
            // or series selection from the UI hits an unknown key.
            format!(
                "{series_instance_uid}{}{}",
                crate::ACQUISITION_KEY_SEPARATOR,
                crate::acquisition_key(acquisition_number)
            )
        } else {
            series_instance_uid.to_string()
        };

        if let Some(volume) = assemble_volume(&group, sort_by_position) {
            let geometry = staged_geometry(&group, volume.spacing.2);
            volumes.insert(key.clone(), VolumeEntry { volume, min_max: None });
            geometries.insert(key, geometry);
        }
    }

    (volumes, geometries)
}

/// Sorts the group's frames and assembles them into one volume, or `None`
/// (with a warning) when the group cannot form a consistent volume:
/// frames without the chosen sort tag are dropped, the volume is stored
/// descending along z for `ImagePositionPatient`, dimensions must match,
/// and spacing is taken from the first frame declaring `PixelSpacing` and
/// `SliceThickness`.
fn assemble_volume(group: &[&StagedFrame], sort_by_position: bool) -> Option<Volume> {
    let mut ordered: Vec<(f32, &StagedFrame)> = group
        .iter()
        .copied()
        .filter_map(|frame| {
            let order = if sort_by_position {
                frame.image_position_patient.map(|position| position[2])
            } else {
                frame.instance_number.map(|number| number as f32)
            };
            order.map(|order| (order, frame))
        })
        .collect();

    if ordered.is_empty() {
        warn!("no sortable frames in acquisition group");
        return None;
    }

    ordered.sort_by(|a, b| a.0.total_cmp(&b.0));
    if sort_by_position {
        ordered.reverse();
    }

    let (rows, cols) = (ordered[0].1.rows as usize, ordered[0].1.cols as usize);
    if ordered
        .iter()
        .any(|(_, frame)| frame.rows as usize != rows || frame.cols as usize != cols)
    {
        warn!("inconsistent image dimensions in acquisition group");
        return None;
    }

    let (row_spacing, col_spacing, slice_thickness) = ordered
        .iter()
        .find_map(|(_, frame)| {
            frame
                .pixel_spacing
                .zip(frame.slice_thickness)
                .map(|((row, col), thickness)| (row, col, thickness))
        })?;

    let depth = ordered.len();
    let mut data = Array3::<u16>::zeros((depth, rows, cols));
    for (index, (_, frame)) in ordered.iter().enumerate() {
        let slice = ArrayView2::from_shape((rows, cols), &frame.pixels[..])
            .expect("frame length was validated against rows * cols");
        data.slice_mut(s![index, .., ..]).assign(&slice);
    }

    let mut volume = Volume::new(data, (row_spacing, col_spacing, slice_thickness));
    volume.signed = group.iter().any(|frame| frame.signed);
    volume.default_window = group.iter().find_map(|frame| frame.default_window);
    Some(volume)
}

/// Geometry of one acquisition group: orientation cosines from the first frame declaring them, origin at the
/// feet-most slice, spacing measured from consecutive positions.
fn staged_geometry(group: &[&StagedFrame], fallback_spacing: f32) -> SeriesGeometry {
    let orientation = group
        .iter()
        .find_map(|frame| frame.image_orientation_patient)
        .unwrap_or([1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

    let mut positions: Vec<[f32; 3]> = group
        .iter()
        .filter_map(|frame| frame.image_position_patient)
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
