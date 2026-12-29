import {
  Component,
  EventEmitter,
  Input,
  Output,
  Signal,
  inject,
  signal,
  WritableSignal,
} from '@angular/core';
import { CommonModule } from '@angular/common';
import { DicomViewer } from '../../../../../../dist/dicom-viewer-rs/dicom_viewer_rs';
import { DicomHierarchy } from '../../models/dicom-hierarchy.model';
import { ViewerMetadata } from '../../models/viewer-metadata.model';
import { MatProgressSpinnerModule } from '@angular/material/progress-spinner';
import { DragAndDropComponent } from '../drag-and-drop/drag-and-drop';
import { MatButtonModule } from '@angular/material/button';
import { MatMenuModule } from '@angular/material/menu';
import { MatCheckboxModule } from '@angular/material/checkbox';
import {
  DecodePoolService,
  filterDicomFiles,
  ProcessFilesOutcome,
} from '../../services/decode-pool.service';

@Component({
  selector: 'image-picker',
  imports: [
    CommonModule,
    MatProgressSpinnerModule,
    MatButtonModule,
    MatMenuModule,
    MatCheckboxModule,
    DragAndDropComponent,
  ],
  templateUrl: './image-picker.html',
  styleUrl: './image-picker.css',
})
export class ImagePickerComponent {
  loading: WritableSignal<boolean | null> = signal(false);
  isDraggedOver: boolean = false;
  singleThreaded: WritableSignal<boolean> = signal(false);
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
    if (!dicomViewer) {
      return;
    }
    this.loading.set(true);
    try {
      const { dicom, skipped } = await filterDicomFiles(files);
      if (dicom.length === 0) {
        throw new Error('no DICOM files found');
      }

      const start = performance.now();
      const outcome: ProcessFilesOutcome = this.singleThreaded()
        ? await this.pool.processSequential(dicom)
        : await this.pool.process(dicom);
      if (outcome.ok.length === 0) {
        throw new Error(
          outcome.failed[0]?.message ?? 'could not process any file'
        );
      }

      // Worker-decoded frames stream into the WASM store, which assembles
      // them into one sorted 3D volume per series (or acquisition group) -
      // exactly what the single-threaded `read_files` path builds.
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
    }
  }

  async handleInputChangeEvent(event: Event): Promise<void> {
    const target = event.target as HTMLInputElement;
    const files = Array.from(target.files || []);
    await this.handleFiles(files);
  }
}
