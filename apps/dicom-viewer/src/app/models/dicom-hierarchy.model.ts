/**
 * Shape of the value returned by `DicomViewer.get_dicom_hierarchy()`.
 *
 * `serde_wasm_bindgen::to_value` (its default serializer) serializes the Rust
 * `BTreeMap` fields as JavaScript `Map` objects, and `Option` fields as
 * `undefined` when absent — hence the `Map` types and optional fields here.
 * Keep in sync with `DicomHierarchy` in `libs/dicom-viewer-rs/src/dicom_hierarchy.rs`.
 */
export interface DicomHierarchy {
  patients: Map<string, Patient>;
}

export interface Patient {
  studies: Map<string, Study>;
}

export interface Study {
  series: Map<string, Serie>;
  study_description?: string;
}

export interface Serie {
  instances: Map<string, Instance>;
  series_number?: number;
  series_description?: string;
  series_date?: string;
  series_time?: string;
  modality?: string;
  body_part_examined?: string;
}

export interface Instance {
  instance_number?: number;
  table_position?: number;
  acquisition_number?: number;
}
