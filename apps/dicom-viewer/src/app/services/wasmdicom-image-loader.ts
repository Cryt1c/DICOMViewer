import { Injectable } from '@angular/core';
import * as cornerstone from '@cornerstonejs/core';
import type { DicomViewer } from '../../../../../dist/dicom-viewer-rs/dicom_viewer_rs';

/**
 * Cornerstone3D image loader and metadata provider backed by the WASM
 * `DicomViewer`.
 *
 * Cornerstone's model is a list of `imageId` strings that it resolves through
 * registered loaders when assembling a volume. All DICOM parsing and volume
 * assembly stays in Rust - this module only serves the raw `u16` slices
 * Cornerstone asks for, together with the geometry metadata it needs
 * (image plane, image pixel, VOI LUT modules).
 *
 * Image ids follow the scheme `wasmdicom:<seriesKey>:<index>` where
 * `index` runs feet-to-head, matching what the WASM `get_slice` returns.
 */

/** Geometry of one series as exported by `DicomViewer.get_series_info`. */
export interface WasmSeriesInfo {
  sliceCount: number;
  rows: number;
  cols: number;
  rowSpacing: number;
  colSpacing: number;
  sliceThickness: number;
  minValue: number;
  maxValue: number;
  signed: boolean;
  /** Window (center, width) declared by the series, or null. */
  defaultWindowCenter: number | null;
  defaultWindowWidth: number | null;
}

/**
 * Offset the WASM decoder applies to signed samples (CT Hounsfield units)
 * so they fit the volume's u16 storage: true HU = value − offset.
 */
export const SIGNED_STORAGE_OFFSET = 32768;

/** Conventional CT soft-tissue window, in Hounsfield units. */
const CT_SOFT_TISSUE_WINDOW = { width: 400, center: 40 };

/**
 * Default window for a series.
 *
 * Preference order:
 *
 * 1. the window the series itself declares (`WindowCenter`/`WindowWidth`)
 *    - already in rescaled units, so it maps directly onto the volume
 *    values (plus the +32768 offset for signed storage)
 * 2. a conventional CT soft-tissue window for signed data: its global min
 *    is typically the padding sentinel (HU −3024, up to a quarter of all
 *    voxels), which would stretch an adaptive [min, max] window ~2000 HU
 *    below real air and render everything washed-out bright
 * 3. the adaptive [min, max] for unsigned data, which spans a benign range
 *
 * Interactive window/level remains available on top of whichever default
 * applies.
 */
export function defaultVoiRange(info: WasmSeriesInfo): {
  lower: number;
  upper: number;
} {
  if (info.defaultWindowCenter != null && info.defaultWindowWidth != null) {
    const center =
      info.defaultWindowCenter + (info.signed ? SIGNED_STORAGE_OFFSET : 0);
    return {
      lower: center - info.defaultWindowWidth / 2,
      upper: center + info.defaultWindowWidth / 2,
    };
  }
  if (info.signed) {
    const center = SIGNED_STORAGE_OFFSET + CT_SOFT_TISSUE_WINDOW.center;
    return {
      lower: center - CT_SOFT_TISSUE_WINDOW.width / 2,
      upper: center + CT_SOFT_TISSUE_WINDOW.width / 2,
    };
  }
  return { lower: info.minValue, upper: info.maxValue };
}

/** Raw pixel data of one slice as exported by `DicomViewer.get_slice`. */
interface WasmSlice {
  data: Uint16Array;
  rows: number;
  cols: number;
}

const WASMDICOM_SCHEME = 'wasmdicom';
const loadedSeries = new Map<string, WasmSeriesInfo>();

/** Builds the image id for one slice of a series. */
export function wasmdicomImageId(seriesKey: string, index: number): string {
  return `${WASMDICOM_SCHEME}:${seriesKey}:${index}`;
}

/** Extracts `{ seriesKey, index }` from a `wasmdicom:` image id. */
function parseImageId(imageId: string): { seriesKey: string; index: number } {
  const [, seriesKey, index] = imageId.split(':');
  return { seriesKey, index: parseInt(index, 10) };
}

/**
 * Metadata provider answering Cornerstone3D's module queries for our image
 * ids. Cornerstone derives the volume geometry (dimensions, spacing, origin,
 * direction) from these values, so they mirror what the Rust volume already
 * knows instead of re-reading DICOM tags.
 *
 * `ImagePositionPatient` z increases with the image index because
 * `get_slice` inverts the volume's descending sort order; with a standard
 * axial orientation this makes Cornerstone's slice-axis spacing come out
 * as the slice thickness.
 */
function metadataProvider(type: string, imageId: string): unknown {
  if (!imageId.startsWith(`${WASMDICOM_SCHEME}:`)) {
    return;
  }
  const { seriesKey, index } = parseImageId(imageId);
  const info = loadedSeries.get(seriesKey);
  if (!info) {
    return;
  }

  switch (type) {
    case 'imagePlaneModule':
      return {
        frameOfReferenceUID: `wasmdicom-${seriesKey}`,
        rows: info.rows,
        columns: info.cols,
        imageOrientationPatient: [1, 0, 0, 0, 1, 0],
        imagePositionPatient: [0, 0, index * info.sliceThickness],
        pixelSpacing: [info.rowSpacing, info.colSpacing],
        sliceThickness: info.sliceThickness,
        sliceNormal: [0, 0, 1],
      };
    case 'imagePixelModule':
      return {
        bitsAllocated: 16,
        bitsStored: 16,
        highBit: 15,
        samplesPerPixel: 1,
        pixelRepresentation: 0,
        photometricInterpretation: 'MONOCHROME2',
      };
    case 'voiLutModule': {
      // Cornerstone derives its own default VOI from this window, so it
      // mirrors `defaultVoiRange` (soft-tissue window for signed CT,
      // adaptive [min, max] for unsigned data).
      const { lower, upper } = defaultVoiRange(info);
      return {
        windowWidth: upper - lower,
        windowCenter: (upper + lower) / 2,
      };
    }
    case 'modalityLutModule':
      // The WASM pipeline already delivers the values it wants displayed;
      // no rescale should be applied on top.
      return { rescaleSlope: 1, rescaleIntercept: 0 };
    case 'generalSeriesModule':
      return { modality: 'CT', seriesInstanceUID: seriesKey };
    default:
      return;
  }
}

/**
 * Serves one raw slice as a Cornerstone3D `IImage`.
 *
 * `get_slice` is synchronous (no WASM borrow can be held by a suspended
 * future), so the promise only exists to satisfy the loader contract.
 */
function wasmdicomImageLoader(
  imageId: string
): cornerstone.Types.IImageLoadObject {
  const { seriesKey, index } = parseImageId(imageId);
  const promise = Promise.resolve().then(() => {
    const dicomViewer = requireDicomViewer();
    const info = loadedSeries.get(seriesKey);
    if (!info) {
      throw new Error(`unknown series ${seriesKey}: not registered`);
    }
    const slice = dicomViewer.get_slice(seriesKey, index) as WasmSlice;
    if (slice.rows !== info.rows || slice.cols !== info.cols) {
      throw new Error(
        `slice ${index} of ${seriesKey} does not match series dimensions`
      );
    }
    const { lower, upper } = defaultVoiRange(info);

    return {
      imageId,
      rows: slice.rows,
      columns: slice.cols,
      width: slice.cols,
      height: slice.rows,
      numberOfComponents: 1,
      color: false,
      rgba: false,
      invert: false,
      minPixelValue: info.minValue,
      maxPixelValue: info.maxValue,
      slope: 1,
      intercept: 0,
      windowCenter: (upper + lower) / 2,
      windowWidth: upper - lower,
      photometricInterpretation: 'MONOCHROME2',
      sliceThickness: info.sliceThickness,
      spacingBetweenSlices: info.sliceThickness,
      getPixelData: () => slice.data,
      sizeInBytes: slice.data.byteLength,
      // Only present so Cornerstone's voxel-manager setup can safely
      // clear the redundant frame copy; the data is served above.
      imageFrame: {
        pixelData: slice.data,
        rows: slice.rows,
        columns: slice.cols,
        numberOfComponents: 1,
        pixelRepresentation: 0,
        bitsAllocated: 16,
      },
    } as unknown as cornerstone.Types.IImage;
  });

  return { promise };
}

let dicomViewerAccessor: (() => DicomViewer) | null = null;

function requireDicomViewer(): DicomViewer {
  const viewer = dicomViewerAccessor?.();
  if (!viewer) {
    throw new Error('wasmdicom loader used before the DicomViewer was ready');
  }
  return viewer;
}

@Injectable({ providedIn: 'root' })
export class WasmdicomImageLoaderService {
  private registered = false;

  /**
   * Wires the loader to the (already initialized) WASM viewer and
   * registers the `wasmdicom:` scheme with Cornerstone3D. Safe to call
   * repeatedly.
   */
  register(getDicomViewer: () => DicomViewer): void {
    dicomViewerAccessor = getDicomViewer;
    if (this.registered) {
      return;
    }
    cornerstone.metaData.addProvider(metadataProvider, 10);
    cornerstone.imageLoader.registerImageLoader(
      WASMDICOM_SCHEME,
      wasmdicomImageLoader
    );
    this.registered = true;
  }

  /**
   * Registers a series with the metadata provider and returns its image
   * ids, ready for `volumeLoader.createAndCacheVolume`.
   */
  async registerSeries(
    dicomViewer: DicomViewer,
    seriesKey: string
  ): Promise<{
    imageIds: string[];
    info: WasmSeriesInfo;
  }> {
    const info = dicomViewer.get_series_info(seriesKey) as WasmSeriesInfo;
    loadedSeries.set(seriesKey, info);
    const imageIds = Array.from({ length: info.sliceCount }, (_, index) =>
      wasmdicomImageId(seriesKey, index)
    );
    return { imageIds, info };
  }
}
