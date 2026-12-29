export interface ProcessedFileMeta {
  rows: number;
  cols: number;
  series_instance_uid: string;
  acquisition_number: number | null;
  image_position_patient: number[] | null;
  image_orientation_patient: number[] | null;
  pixel_spacing: [number, number] | null;
  slice_thickness: number | null;
  signed: boolean;
  default_window: [number, number] | null;
  instance_number: number | null;
  patient_id: string;
  study_instance_uid: string;
  study_description: string | null;
  series_number: number | null;
  series_description: string | null;
  series_date: string | null;
  series_time: string | null;
  modality: string | null;
  body_part_examined: string | null;
  sop_instance_uid: string;
  table_position: number | null;
}

export interface DecodeWorkerRequest {
  id: number;
  file: File;
  wasmModule?: WebAssembly.Module;
}

export interface DecodeWorkerResult {
  type: 'result';
  id: number;
  meta: ProcessedFileMeta;
  /** Raw un-windowed u16 samples of the frame (row-major). */
  pixels: ArrayBuffer;
  readMs: number;
  parseMs: number;
  decodeMs: number;
}

export interface DecodeWorkerError {
  type: 'error';
  id: number;
  message: string;
}

export type DecodeWorkerResponse = DecodeWorkerResult | DecodeWorkerError;
