import {
  Component,
  ElementRef,
  effect,
  EventEmitter,
  inject,
  Input,
  OnDestroy,
  Output,
  signal,
  Signal,
  viewChildren,
} from '@angular/core';
import { CommonModule } from '@angular/common';
import { MatProgressSpinnerModule } from '@angular/material/progress-spinner';
import { MatButtonModule } from '@angular/material/button';
import { MatIconModule } from '@angular/material/icon';
import { MatTooltipModule } from '@angular/material/tooltip';
import * as cornerstone from '@cornerstonejs/core';
import * as cornerstoneTools from '@cornerstonejs/tools';
import type { DicomViewer } from '../../../../../../dist/dicom-viewer-rs/dicom_viewer_rs';
import { ViewerMetadata } from '../../models/viewer-metadata.model';
import {
  defaultVoiRange,
  WasmdicomImageLoaderService,
} from '../../services/wasmdicom-image-loader';

const RENDERING_ENGINE_ID = 'mpr-rendering-engine';
const TOOL_GROUP_ID = 'mpr-tool-group';
const AXIAL_VIEWPORT_ID = 'mpr-axial';
const CORONAL_VIEWPORT_ID = 'mpr-coronal';
const SAGITTAL_VIEWPORT_ID = 'mpr-sagittal';
const VIEWPORT_IDS = [
  AXIAL_VIEWPORT_ID,
  CORONAL_VIEWPORT_ID,
  SAGITTAL_VIEWPORT_ID,
];

type OrientationName = 'axial' | 'coronal' | 'sagittal';

/**
 * MPR viewer powered by Cornerstone3D.
 *
 * The three orthogonal views (axial/coronal/sagittal) are volume viewports
 * sharing one GPU-resident volume, so scrolling, rotating and crosshair
 * sync are pure GPU work - WASM is only involved once per slice while the
 * volume streams in. Slice position and orientation are Cornerstone
 * viewport state, which is why none of it round-trips through the WASM
 * metadata snapshot anymore.
 */
@Component({
  selector: 'dicom-renderer',
  imports: [
    CommonModule,
    MatProgressSpinnerModule,
    MatButtonModule,
    MatTooltipModule,
    MatIconModule,
  ],
  templateUrl: './dicom-renderer.component.html',
  styleUrl: './dicom-renderer.component.scss',
})
export class DicomRendererComponent implements OnDestroy {
  @Input({ required: true }) dicomViewer!: Signal<DicomViewer | null>;
  @Input({ required: true }) metaData!: Signal<ViewerMetadata | null>;
  @Input() isFullscreen = false;
  @Output() fullscreenToggle = new EventEmitter<null>();

  /** Volume (re)load, from `createAndCacheVolume` to first render. */
  isLoading = signal(false);
  /** Current slice index per orientation, read from the viewport cameras. */
  readonly orientations = [
    {
      name: 'axial' as const,
      viewportId: AXIAL_VIEWPORT_ID,
      orientation: cornerstone.Enums.OrientationAxis.AXIAL,
    },
    {
      name: 'coronal' as const,
      viewportId: CORONAL_VIEWPORT_ID,
      orientation: cornerstone.Enums.OrientationAxis.CORONAL,
    },
    {
      name: 'sagittal' as const,
      viewportId: SAGITTAL_VIEWPORT_ID,
      orientation: cornerstone.Enums.OrientationAxis.SAGITTAL,
    },
  ];
  sliceInfo = signal<Record<OrientationName, { index: number; total: number }>>(
    {
      axial: { index: 0, total: 0 },
      coronal: { index: 0, total: 0 },
      sagittal: { index: 0, total: 0 },
    }
  );

  private readonly viewportElements =
    viewChildren<ElementRef<HTMLDivElement>>('viewportElement');
  private readonly hostElement = inject<ElementRef<HTMLElement>>(ElementRef);
  private readonly imageLoader = inject(WasmdicomImageLoaderService);
  private cornerstoneInitialized = false;
  private cameraModifiedListener: ((event: unknown) => void) | null = null;
  private crosshairCenterListener: ((event: unknown) => void) | null = null;
  private renderingEngine: cornerstone.RenderingEngine | null = null;
  private toolGroup: cornerstoneTools.Types.IToolGroup | null = null;
  private loadedVolumeId: string | null = null;
  private loadedSeriesUid: string | null = null;
  /** Image ids of the volume shown last, freed on the next reload. */
  private loadedImageIds: string[] = [];
  /** Default VOI window of the series shown last, for state resets. */
  private loadedVoiRange: { lower: number; upper: number } | null = null;
  private resizeObserver: ResizeObserver | null = null;
  private resizeScheduled = false;

  constructor() {
    effect(() => {
      const dicomViewer = this.dicomViewer();
      const metaData = this.metaData();
      // Reading the view children keeps this effect pending until the
      // viewport divs exist, so `ensureRenderingEngine` always finds them.
      const elements = this.viewportElements();
      const seriesUid = metaData?.currentSeriesInstanceUid;
      if (
        !dicomViewer ||
        !seriesUid ||
        !metaData?.seriesTotal ||
        elements.length < 3
      ) {
        return;
      }
      if (seriesUid === this.loadedSeriesUid || this.isLoading()) {
        return;
      }
      void this.loadSeries(dicomViewer, seriesUid);
    });
    // The host element's size changes with fullscreen toggles (including
    // the animated sidenav collapse) and window resizes. Cornerstone does
    // not observe its elements itself, so drive `onResize` from here.
    if (!this.resizeObserver) {
      this.resizeObserver = new ResizeObserver(() => this.scheduleResize());
      this.resizeObserver.observe(this.hostElement.nativeElement);
    }
  }

  /** Coalesces the resize burst of an animated layout change into one. */
  private scheduleResize(): void {
    if (this.resizeScheduled) {
      return;
    }
    this.resizeScheduled = true;
    requestAnimationFrame(() => {
      this.resizeScheduled = false;
      this.onResize();
    });
  }

  private async loadSeries(
    dicomViewer: DicomViewer,
    seriesUid: string
  ): Promise<void> {
    this.isLoading.set(true);
    try {
      await this.initCornerstone();
      this.ensureRenderingEngine();
      // The previous series' volume must not be reused if this one is
      // re-registered later: drop it (and its cached frames) so the
      // volume below is rebuilt from the current WASM state.
      this.purgePreviousSeries();
      const { imageIds, info } = await this.imageLoader.registerSeries(
        dicomViewer,
        seriesUid
      );
      // The volume id includes the slice count so a re-registered series
      // (e.g. after loading new files) never gets the stale, differently
      // sized cached volume under the same id.
      const volumeId = `wasmdicom-volume-${seriesUid}-${imageIds.length}`;
      const volume = (await cornerstone.volumeLoader.createAndCacheVolume(
        volumeId,
        {
          imageIds,
        }
      )) as cornerstone.Types.IStreamingImageVolume;
      // Cornerstone3D v5 does not stream frames on its own after
      // `createAndCacheVolume` - `load()` must be invoked explicitly
      // (see `BaseVolumeViewport.setDisplaySets`), otherwise the volume
      // stays empty and every viewport renders black. The typings omit the
      // progress callback, but the runtime supports it.
      const loadWithCallback = volume.load.bind(volume) as unknown as (
        callback: (status: {
          success: boolean;
          framesProcessed: number;
        }) => void
      ) => void;
      await new Promise<void>(resolve => {
        loadWithCallback(status => {
          // Resolve once every frame was processed, even if some failed:
          // waiting for `success` would leave the promise (and with it the
          // whole renderer) stuck whenever a single frame errors.
          if (status.framesProcessed === imageIds.length) {
            resolve();
          }
        });
      });

      await cornerstone.setVolumesForViewports(
        this.renderingEngine!,
        [{ volumeId }],
        VIEWPORT_IDS
      );
      this.ensureToolGroup();
      // Cornerstone does not auto-apply the voiLutModule window to volume
      // actors; apply the same default the metadata provider advertises
      // (soft-tissue window for signed CT, adaptive [min, max] for
      // unsigned data) and remember it for state resets.
      const voiRange = defaultVoiRange(info);
      this.loadedVoiRange = voiRange;
      for (const { name, viewportId, orientation } of this.orientations) {
        const viewport = this.renderingEngine!.getViewport(
          viewportId
        ) as cornerstone.Types.IVolumeViewport;
        viewport.setOrientation(orientation);
        viewport.resetCamera();
        viewport.setProperties({ voiRange });
      }
      // The previous series' cache entries were already freed in
      // `purgePreviousSeries` before the new volume was created.
      this.loadedVolumeId = volumeId;
      this.loadedSeriesUid = seriesUid;
      this.loadedImageIds = imageIds;
      this.updateSliceInfo();
      this.renderingEngine!.render();
    } finally {
      this.isLoading.set(false);
    }
  }

  /**
   * Frees the previously shown volume and its cached frames.
   *
   * Progressive loading re-registers the same series with more slices, and
   * `createAndCacheVolume` would otherwise return the old, smaller cached
   * volume (its image ids also carry stale geometry in the image cache).
   */
  private purgePreviousSeries(): void {
    if (this.loadedVolumeId) {
      cornerstone.cache.removeVolumeLoadObject(this.loadedVolumeId);
      this.loadedVolumeId = null;
    }
    const cache = cornerstone.cache as typeof cornerstone.cache & {
      getImageLoadObject?: (imageId: string) => unknown;
      removeImageLoadObject?: (imageId: string) => void;
    };
    for (const imageId of this.loadedImageIds) {
      if (
        typeof cache.getImageLoadObject === 'function' &&
        typeof cache.removeImageLoadObject === 'function' &&
        cache.getImageLoadObject(imageId)
      ) {
        cache.removeImageLoadObject(imageId);
      }
    }
    this.loadedImageIds = [];
    this.loadedSeriesUid = null;
  }

  private async initCornerstone(): Promise<void> {
    if (this.cornerstoneInitialized) {
      return;
    }
    await cornerstone.init();
    cornerstoneTools.init();
    this.imageLoader.register(() => this.dicomViewer()!);
    this.cameraModifiedListener = () => this.updateSliceInfo();
    cornerstone.eventTarget.addEventListener(
      cornerstone.Enums.Events.CAMERA_MODIFIED,
      this.cameraModifiedListener
    );
    // The CrosshairsTool moves the viewport cameras with
    // `_ignoreFiredEvents` set, so CAMERA_MODIFIED never fires during a
    // crosshair drag. It does emit CROSSHAIR_TOOL_CENTER_CHANGED on the
    // same core eventTarget after the cameras have moved, though.
    this.crosshairCenterListener = () => this.updateSliceInfo();
    cornerstone.eventTarget.addEventListener(
      cornerstoneTools.Enums.Events.CROSSHAIR_TOOL_CENTER_CHANGED,
      this.crosshairCenterListener
    );
    this.cornerstoneInitialized = true;
  }

  private ensureRenderingEngine(): void {
    if (this.renderingEngine) {
      return;
    }
    const { ViewportType } = cornerstone.Enums;
    this.renderingEngine = new cornerstone.RenderingEngine(RENDERING_ENGINE_ID);
    for (const [index, { viewportId }] of this.orientations.entries()) {
      const element = this.viewportElements()[index].nativeElement;
      this.renderingEngine.enableElement({
        viewportId,
        type: ViewportType.ORTHOGRAPHIC,
        element,
      });
    }
  }

  private ensureToolGroup(): void {
    if (this.toolGroup) {
      return;
    }
    const { MouseBindings, KeyboardBindings } = cornerstoneTools.Enums;
    const toolGroup =
      cornerstoneTools.ToolGroupManager.createToolGroup(TOOL_GROUP_ID)!;
    for (const viewportId of VIEWPORT_IDS) {
      toolGroup.addViewport(viewportId, RENDERING_ENGINE_ID);
    }
    for (const tool of [
      cornerstoneTools.CrosshairsTool,
      cornerstoneTools.TrackballRotateTool,
      cornerstoneTools.WindowLevelTool,
      cornerstoneTools.PanTool,
      cornerstoneTools.ZoomTool,
      cornerstoneTools.StackScrollTool,
    ]) {
      cornerstoneTools.addTool(tool);
      toolGroup.addTool(tool.toolName);
    }
    // Primary drag moves the crosshair through all three views at once.
    toolGroup.setToolActive(cornerstoneTools.CrosshairsTool.toolName, {
      bindings: [{ mouseButton: MouseBindings.Primary }],
    });
    // Shift + drag rotates the whole MPR grid around the crosshair.
    toolGroup.setToolActive(cornerstoneTools.TrackballRotateTool.toolName, {
      bindings: [
        {
          mouseButton: MouseBindings.Primary,
          modifierKey: KeyboardBindings.Shift,
        },
      ],
    });
    toolGroup.setToolActive(cornerstoneTools.WindowLevelTool.toolName, {
      bindings: [{ mouseButton: MouseBindings.Secondary }],
    });
    toolGroup.setToolActive(cornerstoneTools.PanTool.toolName, {
      bindings: [{ mouseButton: MouseBindings.Auxiliary }],
    });
    toolGroup.setToolActive(cornerstoneTools.ZoomTool.toolName, {
      bindings: [{ mouseButton: MouseBindings.Wheel }],
    });
    // Ctrl + drag scrolls through slices; the plain wheel stays zoom.
    toolGroup.setToolActive(cornerstoneTools.StackScrollTool.toolName, {
      bindings: [
        {
          mouseButton: MouseBindings.Primary,
          modifierKey: KeyboardBindings.Ctrl,
        },
      ],
    });
    this.toolGroup = toolGroup;
  }

  /**
   * Reads the current slice position out of each viewport camera.
   *
   * Index and total both come from the viewport itself: its slice axis
   * depends on the volume's real orientation, so counting via the raw
   * volume dimensions (`sliceCount`/`rows`/`cols`) would mislabel any
   * non-axial acquisition. `getNumberOfSlices` exists at runtime but is
   * missing from the typings, like other Cornerstone3D v5 gaps.
   */
  private updateSliceInfo(): void {
    if (!this.renderingEngine) {
      return;
    }
    const sliceInfoOf = (viewportId: string) => {
      const viewport = this.renderingEngine!.getViewport(
        viewportId
      ) as cornerstone.Types.IVolumeViewport & {
        getNumberOfSlices: () => number | undefined;
      };
      // `getSliceIndex` returns NaN when the camera position cannot be
      // mapped onto the slice axis (e.g. a one-slice series), so guard
      // both bounds instead of clamping - `Math.max(NaN, 0)` is NaN.
      const index = viewport.getSliceIndex();
      return {
        index: Number.isFinite(index) ? Math.max(index, 0) : 0,
        total: viewport.getNumberOfSlices() ?? 0,
      };
    };
    this.sliceInfo.set({
      axial: sliceInfoOf(AXIAL_VIEWPORT_ID),
      coronal: sliceInfoOf(CORONAL_VIEWPORT_ID),
      sagittal: sliceInfoOf(SAGITTAL_VIEWPORT_ID),
    });
  }

  /**
   * Toggling fullscreen only swaps CSS classes - no browser resize event
   * fires - so Cornerstone must be told explicitly. The ResizeObserver
   * (attached in the constructor) fires once the fullscreen layout -
   * including the animated sidenav collapse - has settled, and
   * `onResize` then rebuilds the canvases at the new size with
   * `keepCamera`, so resolution is restored and the crosshair stays at
   * its anatomical position.
   */
  ngOnDestroy(): void {
    this.resizeObserver?.disconnect();
    this.resizeObserver = null;
  }

  /** Re-renders Cornerstone's canvases after layout changes. */
  onResize(): void {
    if (!this.renderingEngine) {
      return;
    }
    // keepCamera = true rescales pan/zoom and camera (crosshair) position
    // to the new element size instead of leaving them in stale pixel
    // coordinates.
    this.renderingEngine.resize(true, true);
    this.renderingEngine.render();
  }

  /**
   * Restores the initial Cornerstone3D state of all viewports: camera
   * position (and with it the crosshair position, which the crosshairs
   * tool derives from the camera), zoom, pan and the default
   * window/level of the loaded series.
   */
  resetCornerstoneState(): void {
    if (!this.renderingEngine) {
      return;
    }
    for (const { viewportId } of this.orientations) {
      const viewport = this.renderingEngine.getViewport(
        viewportId
      ) as cornerstone.Types.IVolumeViewport;
      viewport.resetCamera();
      if (this.loadedVoiRange) {
        viewport.setProperties({ voiRange: this.loadedVoiRange });
      }
    }
    this.updateSliceInfo();
    this.renderingEngine.render();
  }
}
