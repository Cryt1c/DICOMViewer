/// <reference lib="webworker" />
import {
  initDicomViewerRs,
  parse_file,
} from '../../../../../libs/dicom-viewer-rs/public-api';
import {
  DecodeWorkerRequest,
  DecodeWorkerResponse,
  ProcessedFileMeta,
} from '../models/processed-file.model';

let wasmReady: Promise<unknown> | null = null;

function ensureWasm(wasmModule?: WebAssembly.Module): Promise<unknown> {
  if (!wasmReady) {
    wasmReady = wasmModule
      ? initDicomViewerRs({ module_or_path: wasmModule })
      : initDicomViewerRs();
  }
  return wasmReady;
}

addEventListener(
  'message',
  async ({ data }: MessageEvent<DecodeWorkerRequest>) => {
    try {
      await ensureWasm(data.wasmModule);

      const bytes = new Uint8Array(await data.file.arrayBuffer());
      const parsed = parse_file(bytes);
      const processed = parsed.decode();
      const meta = processed.meta() as ProcessedFileMeta;
      const pixels = processed.pixels() as Uint16Array;
      processed.free();
      parsed.free();

      const pixelsBuffer = pixels.slice().buffer;
      const response: DecodeWorkerResponse = {
        type: 'result',
        id: data.id,
        meta,
        pixels: pixelsBuffer,
      };
      postMessage(response, [pixelsBuffer]);
    } catch (error: unknown) {
      const response: DecodeWorkerResponse = {
        type: 'error',
        id: data.id,
        message: error instanceof Error ? error.message : String(error),
      };
      postMessage(response);
    }
  }
);
