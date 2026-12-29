import {
  Component,
  EventEmitter,
  Input,
  Output,
  Signal,
  booleanAttribute,
  computed,
  inject,
  signal,
  WritableSignal,
} from '@angular/core';
import { CommonModule } from '@angular/common';
import { DicomViewer } from '../../../../../../dist/dicom-viewer-rs/dicom_viewer_rs';
import { DicomHierarchy } from '../../models/dicom-hierarchy.model';
import { ViewerMetadata } from '../../models/viewer-metadata.model';
import { MatProgressSpinnerModule } from '@angular/material/progress-spinner';
import { MatProgressBarModule } from '@angular/material/progress-bar';
import { DragAndDropComponent } from '../drag-and-drop/drag-and-drop';
import { MatButtonModule } from '@angular/material/button';
import { MatMenuModule } from '@angular/material/menu';
import { MatIconModule } from '@angular/material/icon';
import {
  DecodePoolService,
  filterDicomFiles,
  DecodeProgress,
  ProcessFilesOutcome,
} from '../../services/decode-pool.service';

@Component({
  selector: 'image-picker',
  imports: [
    CommonModule,
    MatProgressSpinnerModule,
    MatProgressBarModule,
    MatButtonModule,
    MatMenuModule,
    MatIconModule,
    DragAndDropComponent,
  ],
  templateUrl: './image-picker.html',
  styleUrl: './image-picker.css',
})
export class ImagePickerComponent {
  loading: WritableSignal<boolean | null> = signal(false);
  /** Decode progress while loading, null before/after. */
  progress: WritableSignal<DecodeProgress | null> = signal(null);
  /** Per-file failures of the last load, shown in an expandable list. */
  failedFiles: WritableSignal<{ name: string; message: string }[]> = signal(
    []
  );
  loadingTitle = computed(() => {
    const p = this.progress();
    return p ? `Decoding ${p.done}/${p.total} files…` : 'Decoding DICOM files…';
  });
  progressPercent = computed(() => {
    const p = this.progress();
    return p && p.total > 0 ? (p.done / p.total) * 100 : 0;
  });
  isDraggedOver: boolean = false;
  /** True = large first-run drop zone, false = compact toolbar row. */
  @Input({ transform: booleanAttribute }) centered = false;
  private pool = inject(DecodePoolService);
  @Input({ required: true }) dicomViewer!: Signal<DicomViewer | null>;
  @Input({ required: true })
  dicomHierarchy!: WritableSignal<DicomHierarchy | null>;
  @Output() metadataChange = new EventEmitter<ViewerMetadata>();
  @Output() openSnackBar = new EventEmitter<{
    message: string;
    action: string;
  }>();

  async handleFiles(files: File[]): Promise<void> {
    const dicomViewer = this.dicomViewer();
    // A second drop during a running load would interleave two decodes;
    // the drop targets are disabled meanwhile, this is the backstop.
    if (!dicomViewer || this.loading()) {
      return;
    }
    this.loading.set(true);
    this.progress.set(null);
    this.failedFiles.set([]);
    try {
      const { dicom, skipped } = await filterDicomFiles(files);
      if (dicom.length === 0) {
        throw new Error('no DICOM files found');
      }

      const start = performance.now();
      const outcome: ProcessFilesOutcome = await this.pool.process(
        dicom,
        progress => this.progress.set(progress)
      );
      if (outcome.ok.length === 0) {
        this.failedFiles.set(outcome.failed);
        throw new Error(
          outcome.failed[0]?.message ?? 'could not process any file'
        );
      }

      // Worker-decoded frames stream into the WASM store, which assembles
      // them into one sorted 3D volume per series (or acquisition group).
      dicomViewer.begin_read();
      for (const file of outcome.ok) {
        dicomViewer.add_processed_file(file.meta, file.pixels);
      }
      dicomViewer.finish_read();
      const totalMs = performance.now() - start;

      console.log(
        `dicom load: ${outcome.ok.length}/${dicom.length} files | file reading Σ${outcome.readMs.toFixed(0)}ms, parsing Σ${outcome.parseMs.toFixed(0)}ms, decoding Σ${outcome.decodeMs.toFixed(0)}ms, total ${totalMs.toFixed(0)}ms`
      );

      const dicomHierarchy: DicomHierarchy = dicomViewer.get_dicom_hierarchy();
      this.dicomHierarchy.set(dicomHierarchy);
      const metadata: ViewerMetadata = dicomViewer.get_metadata();
      this.metadataChange.emit(metadata);
      const failedSuffix =
        outcome.failed.length > 0 ? `, ${outcome.failed.length} failed` : '';
      const skippedSuffix = skipped > 0 ? `, ${skipped} non-DICOM skipped` : '';
      this.failedFiles.set(outcome.failed);
      this.openSnackBar.emit({
        message:
          '✅ ' +
          metadata.total +
          ' files successfully loaded' +
          failedSuffix +
          skippedSuffix,
        action: 'Close',
      });
    } catch (error: any) {
      this.dicomHierarchy.set(null);
      const metadata: ViewerMetadata = dicomViewer.get_metadata();
      this.metadataChange.emit(metadata);
      this.openSnackBar.emit({
        message: '⚠️ Could not load files: ' + error.message,
        action: 'Close',
      });
    } finally {
      this.loading.set(false);
      this.progress.set(null);
    }
  }

  async handleInputChangeEvent(event: Event): Promise<void> {
    const target = event.target as HTMLInputElement;
    const files = Array.from(target.files || []);
    await this.handleFiles(files);
  }
}
