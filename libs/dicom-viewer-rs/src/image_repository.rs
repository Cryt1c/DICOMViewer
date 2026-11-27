use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::processing::ProcessedFileMeta;
use dicom_pixeldata::image::{ImageBuffer, Luma};
use dicom_volume::{
    enums::{Interpolation, Orientation},
    gpu_interpolator::GpuInterpolator,
    volume::Volume,
};
use ndarray::{Array2, Array3, s};
use thiserror::Error;
use tracing::{info, warn};

const ACQUISITION_KEY_SEPARATOR: &str = "_acq_";
const UNKNOWN_ACQUISITION_KEY: &str = "Unknown";

/// Formats the acquisition part of a volume key the same way the
/// dicom-tree component groups its instances: acquisitions without a
/// number are labeled "Unknown".
fn acquisition_key(acquisition_number: Option<u16>) -> String {
    acquisition_number
        .map(|acquisition_number| acquisition_number.to_string())
        .unwrap_or_else(|| UNKNOWN_ACQUISITION_KEY.to_string())
}

/// A decoded frame waiting for `build_volumes`, together with the physical
/// geometry needed to sort it and to give the resulting volume a spacing.
struct PendingFrame {
    acquisition_number: Option<u16>,
    image_position_z: Option<f32>,
    order: f32,
    pixel_spacing_row: Option<f32>,
    pixel_spacing_col: Option<f32>,
    slice_thickness: Option<f32>,
    pixels: Array2<u16>,
}

#[derive(Error, Debug)]
pub enum ImageRepositoryError {
    #[error("Frame buffer length {actual} does not match dimensions {width}x{height}")]
    FrameSizeMismatch {
        actual: usize,
        width: u32,
        height: u32,
    },
}

pub struct ImageRepository {
    volumes: BTreeMap<String, VolumeEntry>,
    /// Frames buffered between `begin_read` and `build_volumes`, grouped by
    /// series instance UID.
    pending: BTreeMap<String, Vec<PendingFrame>>,
    use_gpu: bool,
}

struct VolumeEntry {
    volume: Volume,
    gpu_interpolator: Option<GpuInterpolator>,
    gpu_init_attempted: bool,
}

impl ImageRepository {
    pub fn new() -> Self {
        Self {
            volumes: BTreeMap::new(),
            pending: BTreeMap::new(),
            use_gpu: true,
        }
    }

    /// Drops frames buffered by an unfinished read so a retried load never
    /// mixes two batches.
    pub fn begin_read(&mut self) {
        self.pending.clear();
    }

    /// Buffers one frame decoded in a worker (see `processing::parse_file`).
    pub fn add_frame(
        &mut self,
        meta: &ProcessedFileMeta,
        frame: Vec<u16>,
    ) -> Result<(), ImageRepositoryError> {
        let width = meta.width as usize;
        let height = meta.height as usize;
        if frame.len() != width * height {
            return Err(ImageRepositoryError::FrameSizeMismatch {
                actual: frame.len(),
                width: meta.width,
                height: meta.height,
            });
        }
        let pixels = Array2::from_shape_vec((height, width), frame).expect(
            "shape is valid because the buffer length was just checked against the dimensions",
        );
        let pending_frame = PendingFrame {
            acquisition_number: meta.acquisition_number,
            image_position_z: meta.image_position_z,
            order: meta.order,
            pixel_spacing_row: meta.pixel_spacing_row,
            pixel_spacing_col: meta.pixel_spacing_col,
            slice_thickness: meta.slice_thickness,
            pixels,
        };
        self.pending
            .entry(meta.series_instance_uid.clone())
            .or_default()
            .push(pending_frame);
        Ok(())
    }

    /// Assembles the buffered frames into volumes and replaces all
    /// previously loaded ones. Returns the number of frames consumed.
    ///
    /// A series with more than one acquisition number is split into one
    /// volume per acquisition, keyed `{series instance UID}_acq_{
    /// acquisition number}` so the keys match the acquisition sub-nodes the
    /// dicom-tree emits; a single-acquisition series keeps its plain
    /// series instance UID as key.
    pub fn build_volumes(&mut self) -> usize {
        let pending = std::mem::take(&mut self.pending);
        let mut volumes = BTreeMap::new();
        let mut total = 0;

        for (series_instance_uid, frames) in pending {
            total += frames.len();
            let mut acquisitions: BTreeMap<Option<u16>, Vec<PendingFrame>> = BTreeMap::new();
            for frame in frames {
                acquisitions
                    .entry(frame.acquisition_number)
                    .or_default()
                    .push(frame);
            }

            if acquisitions.len() > 1 {
                for (acquisition_number, acquisition_frames) in acquisitions {
                    let key = format!(
                        "{series_instance_uid}{ACQUISITION_KEY_SEPARATOR}{}",
                        acquisition_key(acquisition_number)
                    );
                    if let Some(volume) = Self::build_volume(&acquisition_frames) {
                        volumes.insert(key, volume);
                    }
                }
            } else if let Some((_, acquisition_frames)) = acquisitions.into_iter().next() {
                if let Some(volume) = Self::build_volume(&acquisition_frames) {
                    volumes.insert(series_instance_uid, volume);
                }
            }
        }

        self.add_volumes(volumes);
        total
    }

    /// Stacks one acquisition's frames into a volume, sorted spatially.
    /// Returns `None` (and skips just this series) when the frames cannot
    /// form a coherent volume, instead of failing the whole load.
    fn build_volume(frames: &[PendingFrame]) -> Option<Volume> {
        let first = frames.first()?;
        let (height, width) = first.pixels.dim();
        if frames
            .iter()
            .any(|frame| frame.pixels.dim() != first.pixels.dim())
        {
            warn!("Skipping volume: inconsistent frame dimensions");
            return None;
        }

        let spacing_row = frames.iter().find_map(|frame| frame.pixel_spacing_row)?;
        let spacing_col = frames.iter().find_map(|frame| frame.pixel_spacing_col)?;
        let slice_thickness = frames.iter().find_map(|frame| frame.slice_thickness)?;

        let mut ordered: Vec<&PendingFrame> = frames.iter().collect();
        if frames.iter().all(|frame| frame.image_position_z.is_some()) {
            // Spatial ordering, mirroring dicom_volume's VolumeLoader with
            // SortBy::ImagePositionPatient: sort ascending by z, then
            // reverse.
            ordered.sort_by(|a, b| {
                a.image_position_z
                    .partial_cmp(&b.image_position_z)
                    .unwrap_or(Ordering::Equal)
            });
            ordered.reverse();
        } else {
            // Fallback for series without ImagePositionPatient: table
            // position / instance number, ascending.
            ordered.sort_by(|a, b| a.order.partial_cmp(&b.order).unwrap_or(Ordering::Equal));
        }

        let depth = ordered.len();
        let mut data = Array3::<u16>::zeros((depth, height, width));
        for (slice, frame) in ordered.iter().enumerate() {
            data.slice_mut(s![slice, .., ..]).assign(&frame.pixels);
        }
        // Volume::new expects spacing as (x, y, z). PixelSpacing is
        // (row spacing, column spacing): row spacing is the vertical
        // distance along Y, column spacing the horizontal distance along X.
        Some(Volume::new(
            data,
            (spacing_col, spacing_row, slice_thickness),
        ))
    }

    pub fn first_volume_key(&self) -> Option<String> {
        self.volumes.keys().next().cloned()
    }

    pub fn set_use_gpu(&mut self, use_gpu: bool) {
        self.use_gpu = use_gpu;
        if use_gpu {
            for entry in self.volumes.values_mut() {
                entry.gpu_init_attempted = false;
            }
        }
    }

    fn get_entry_mut(
        &mut self,
        series_instance_uid_option: &Option<String>,
    ) -> Option<&mut VolumeEntry> {
        match series_instance_uid_option {
            Some(series_instance_uid) => self.volumes.get_mut(series_instance_uid),
            None => self.volumes.values_mut().next(),
        }
    }

    pub async fn ensure_gpu_interpolator(
        &mut self,
        series_instance_uid_option: &Option<String>,
    ) -> bool {
        if !self.use_gpu {
            return false;
        }

        let Some(entry) = self.get_entry_mut(series_instance_uid_option) else {
            return false;
        };

        if entry.gpu_interpolator.is_none() && !entry.gpu_init_attempted {
            entry.gpu_init_attempted = true;
            entry.gpu_interpolator =
                GpuInterpolator::try_new(&entry.volume.data, entry.volume.spacing).await;
            if entry.gpu_interpolator.is_some() {
                info!("GPU interpolation enabled");
            } else {
                info!("GPU interpolation unavailable, falling back to CPU");
            }
        }

        entry.gpu_interpolator.is_some()
    }

    pub fn is_gpu_active(&self, series_instance_uid_option: &Option<String>) -> bool {
        if !self.use_gpu {
            return false;
        }

        let entry = match series_instance_uid_option {
            Some(series_instance_uid) => self.volumes.get(series_instance_uid),
            None => self.volumes.values().next(),
        };
        entry.is_some_and(|entry| entry.gpu_interpolator.is_some())
    }

    pub fn get_total_from_axis(
        &self,
        series_instance_uid_option: &Option<String>,
        mpr_orientation: Orientation,
    ) -> usize {
        let volume = match series_instance_uid_option {
            Some(series_instance_uid) => self
                .volumes
                .get(series_instance_uid)
                .map(|entry| &entry.volume),
            None => self.volumes.values().next().map(|entry| &entry.volume),
        };
        let Some(volume) = volume else {
            return 0;
        };
        match mpr_orientation {
            Orientation::Axial => volume.dim().0,
            Orientation::Coronal => volume.dim().1,
            Orientation::Sagittal => volume.dim().2,
        }
    }

    pub fn add_volumes(&mut self, volumes: BTreeMap<String, Volume>) {
        self.volumes = volumes
            .into_iter()
            .map(|(key, volume)| {
                (
                    key,
                    VolumeEntry {
                        volume,
                        gpu_interpolator: None,
                        gpu_init_attempted: false,
                    },
                )
            })
            .collect();
    }

    pub async fn get_image_at_index(
        &mut self,
        series_instance_uid_option: &Option<String>,
        index: usize,
        orientation: Orientation,
    ) -> Option<ImageBuffer<Luma<u8>, Vec<u8>>> {
        // The GPU interpolator uploads the whole volume to a 3D texture, so
        // only initialize it once we actually need an interpolated slice.
        // Axial slices are already isotropic in-plane and are read directly.
        if self.use_gpu && !matches!(orientation, Orientation::Axial) {
            self.ensure_gpu_interpolator(series_instance_uid_option)
                .await;
        }

        let use_gpu = self.use_gpu;
        let entry = self.get_entry_mut(series_instance_uid_option)?;
        let gpu_interpolator = if use_gpu {
            entry.gpu_interpolator.as_mut()
        } else {
            None
        };

        entry
            .volume
            .get_image_from_axis(index, orientation, Interpolation::Linear, gpu_interpolator)
            .await
    }
}
