use dicom_volume::volume::Volume;
use ndarray::s;
use rayon::prelude::*;
use std::collections::BTreeMap;

/// Holds one assembled [`Volume`] per series (or per acquisition group,
/// keyed `"{seriesUid}_acq_{n}"`).
///
/// Cornerstone3D takes over rendering and MPR slicing on the GPU, so the
/// repository no longer renders anything - it only hands raw, un-windowed
/// `u16` slice data to JS through `DicomViewer::get_slice`.
pub struct ImageRepository {
    volumes: BTreeMap<String, VolumeEntry>,
    geometries: BTreeMap<String, SeriesGeometry>,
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

impl ImageRepository {
    pub fn new() -> Self {
        Self {
            volumes: BTreeMap::new(),
            geometries: BTreeMap::new(),
        }
    }

    pub fn add_volumes(
        &mut self,
        volumes: BTreeMap<String, Volume>,
        geometries: BTreeMap<String, SeriesGeometry>,
    ) {
        self.volumes = volumes
            .into_iter()
            .map(|(key, volume)| (key, VolumeEntry { volume, min_max: None }))
            .collect();
        self.geometries = geometries;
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
        let (slice_count, rows, cols, row_spacing, col_spacing, slice_thickness, signed) = {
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
