import {
  Component,
  HostListener,
  inject,
  signal,
  ViewChild,
  WritableSignal,
} from '@angular/core';
import { RouterOutlet } from '@angular/router';
import { DicomViewer } from '../../../../libs/dicom-viewer-rs/public-api';
import { DecodePoolService } from './services/decode-pool.service';
import { MatSnackBar } from '@angular/material/snack-bar';
import { MatSidenavModule } from '@angular/material/sidenav';
import { MatIconModule } from '@angular/material/icon';
import { DicomTreeComponent } from './components/dicom-tree/dicom-tree.component';
import { DicomHierarchy } from './models/dicom-hierarchy.model';
import { ViewerMetadata } from './models/viewer-metadata.model';
import { DicomRendererComponent } from './components/dicom-renderer/dicom-renderer.component';
import { ImagePickerComponent } from './components/image-picker/image-picker';
import { collectDroppedFiles } from './components/drag-and-drop/drag-and-drop';

@Component({
  selector: 'app-root',
  imports: [
    RouterOutlet,
    DicomTreeComponent,
    DicomRendererComponent,
    MatSidenavModule,
    MatIconModule,
    ImagePickerComponent,
  ],
  templateUrl: './app.component.html',
  styleUrl: './app.component.scss',
})
export class AppComponent {
  title = 'DICOMViewer';
  dicomViewer: WritableSignal<DicomViewer | null> = signal(null);
  metaData: WritableSignal<ViewerMetadata | null> = signal(null);
  dicomHierarchy: WritableSignal<DicomHierarchy | null> = signal(null);
  isFullscreen: WritableSignal<boolean> = signal(false);
  /** A file drag is hovering over the window; shows the drop overlay. */
  windowDragOver: WritableSignal<boolean> = signal(false);
  @ViewChild(ImagePickerComponent) imagePicker?: ImagePickerComponent;
  private _snackBar = inject(MatSnackBar);
  private pool = inject(DecodePoolService);

  @HostListener('document:keydown', ['$event'])
  handleKeydown(event: KeyboardEvent) {
    if (event.target instanceof HTMLInputElement) {
      return;
    }
    if (event.key === 'f' || event.key === 'F') {
      this.toggleFullscreen();
    } else if (event.key === 'Escape' && this.isFullscreen()) {
      this.isFullscreen.set(false);
    }
  }

  /**
   * Whole-window drop support: while a file drag moves over the window
   * (outside the dedicated drop zones, which preventDefault themselves and
   * thus suppress this handler) a full-screen overlay invites the drop.
   */
  @HostListener('document:dragover', ['$event'])
  onDocumentDragOver(event: DragEvent) {
    const handledByDropZone = event.defaultPrevented;
    const isFileDrag = event.dataTransfer?.types.includes('Files');
    event.preventDefault();
    if (!handledByDropZone && isFileDrag && !this.imagePicker?.loading()) {
      this.windowDragOver.set(true);
    }
  }

  @HostListener('document:dragleave', ['$event'])
  onDocumentDragLeave(event: DragEvent) {
    // Fires for every child element too; only leaving the window counts.
    if (!event.relatedTarget) {
      this.windowDragOver.set(false);
    }
  }

  @HostListener('document:drop', ['$event'])
  async onDocumentDrop(event: DragEvent) {
    const handledByDropZone = event.defaultPrevented;
    event.preventDefault();
    this.windowDragOver.set(false);
    if (
      handledByDropZone ||
      !event.dataTransfer ||
      this.imagePicker?.loading()
    ) {
      return;
    }
    const files = await collectDroppedFiles(event.dataTransfer.items);
    await this.imagePicker?.handleFiles(files);
  }

  toggleFullscreen() {
    this.isFullscreen.update(v => !v);
  }

  async ngOnInit() {
    await this.pool.initWasm();
    this.dicomViewer.set(DicomViewer.new());
  }

  setSeriesFilter(seriesInstanceUid: string) {
    const dicomViewer = this.dicomViewer();
    if (!dicomViewer) {
      return;
    }
    // All WASM exports are synchronous now that rendering lives in
    // Cornerstone3D, so there is no borrow overlap to serialize anymore.
    this.metaData.set(
      dicomViewer.set_current_series_instance_uid(seriesInstanceUid)
    );
  }

  public openSnackBar(event: { message: string; action: string }) {
    this._snackBar.open(event.message, event.action, { duration: 3000 });
  }

  onMetadata(metadata: ViewerMetadata) {
    this.metaData.set(metadata);
  }
}
