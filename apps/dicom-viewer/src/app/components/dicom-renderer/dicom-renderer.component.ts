import {
  Component,
  ElementRef,
  effect,
  EventEmitter,
  inject,
  Input,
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
  WasmdicomImageLoaderService,
  WasmSeriesInfo,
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
export class DicomRendererComponent {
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
  sliceInfo = signal<Record<OrientationName, number>>({
    axial: 0,
    coronal: 0,
    sagittal: 0,
  });

  private readonly viewportElements =
    viewChildren<ElementRef<HTMLDivElement>>('viewportElement');
  private readonly imageLoader = inject(WasmdicomImageLoaderService);
  private cornerstoneInitialized = false;
  private cameraModifiedListener: ((event: unknown) => void) | null = null;
  private renderingEngine: cornerstone.RenderingEngine | null = null;
  private toolGroup: cornerstoneTools.Types.IToolGroup | null = null;
  private loadedVolumeId: string | null = null;
  private loadedSeriesUid: string | null = null;
  /** Geometry of the series shown last, for the per-orientation slice totals. */
  private loadedSeriesInfo: WasmSeriesInfo | null = null;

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
      if (seriesUid === this.loadedSeriesUid) {
        return;
      }
      void this.loadSeries(dicomViewer, seriesUid);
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
      const { imageIds, info } = await this.imageLoader.registerSeries(
        dicomViewer,
        seriesUid
      );
      const volumeId = `wasmdicom-volume-${seriesUid}`;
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
          if (status.success && status.framesProcessed === imageIds.length) {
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
      for (const { name, viewportId, orientation } of this.orientations) {
        const viewport = this.renderingEngine!.getViewport(
          viewportId
        ) as cornerstone.Types.IVolumeViewport;
        viewport.setOrientation(orientation);
        viewport.resetCamera();
        // Cornerstone does not auto-apply the voiLutModule window/level to
        // volume actors (it would otherwise fall back to the full 16-bit
        // range, which renders a nearly black viewport). Use the volume
        // min/max the WASM side computed so the default windowing always
        // spans the actual value range.
        viewport.setProperties({
          voiRange: { lower: info.minValue, upper: info.maxValue },
        });
      }
      // The previous volume is no longer referenced by any viewport, so
      // free its (potentially large) cache entry.
      if (this.loadedVolumeId && this.loadedVolumeId !== volumeId) {
        cornerstone.cache.removeVolumeLoadObject(this.loadedVolumeId);
      }
      this.loadedVolumeId = volumeId;
      this.loadedSeriesUid = seriesUid;
      this.loadedSeriesInfo = info;
      this.updateSliceInfo();
      this.renderingEngine!.render();
    } finally {
      this.isLoading.set(false);
    }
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

  /** Reads the current slice index out of each viewport camera. */
  private updateSliceInfo(): void {
    if (!this.renderingEngine) {
      return;
    }
    const sliceIndex = (viewportId: string): number =>
      (
        this.renderingEngine!.getViewport(
          viewportId
        ) as cornerstone.Types.IVolumeViewport
      ).getSliceIndex();
    this.sliceInfo.set({
      axial: sliceIndex(AXIAL_VIEWPORT_ID),
      coronal: sliceIndex(CORONAL_VIEWPORT_ID),
      sagittal: sliceIndex(SAGITTAL_VIEWPORT_ID),
    });
  }

  /**
   * Slice count per orientation: axial slices along the volume z axis,
   * coronal along rows (y) and sagittal along columns (x).
   */
  sliceTotal(name: OrientationName): number {
    const info = this.loadedSeriesInfo;
    if (!info) {
      return 0;
    }
    switch (name) {
      case 'axial':
        return info.sliceCount;
      case 'coronal':
        return info.rows;
      case 'sagittal':
        return info.cols;
    }
  }

  /** Re-renders Cornerstone's canvases after layout changes. */
  onResize(): void {
    if (!this.renderingEngine) {
      return;
    }
    this.renderingEngine.resize();
    this.renderingEngine.render();
  }
}
