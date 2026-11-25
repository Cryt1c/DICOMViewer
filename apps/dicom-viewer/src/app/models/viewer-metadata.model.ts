/**
 * Plain JS snapshot of the viewer state produced by `MetaData` in
 * `libs/dicom-viewer-rs/src/lib.rs` (serialized with camelCase field names).
 *
 * It is a detached copy: the viewer never mutates an object JS already holds,
 * so a fresh snapshot has to be requested after every mutation.
 *
 * Slice position and MPR orientation used to live here when rendering
 * happened in WASM. They are Cornerstone3D viewport state now, so this
 * only tracks what has been loaded and which series is selected.
 */
export interface ViewerMetadata {
  total: number;
  seriesTotal: number;
  currentSeriesInstanceUid: string | null;
}
