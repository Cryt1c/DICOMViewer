import {
  Component,
  HostListener,
  inject,
  signal,
  WritableSignal,
} from '@angular/core';
import { RouterOutlet } from '@angular/router';
import { DicomViewer } from '../../../../libs/dicom-viewer-rs/public-api';
import { DecodePoolService } from './services/decode-pool.service';
import { MatSnackBar } from '@angular/material/snack-bar';
import { MatSidenavModule } from '@angular/material/sidenav';
import { DicomTreeComponent } from './components/dicom-tree/dicom-tree.component';
import { DicomHierarchy } from './models/dicom-hierarchy.model';
import { ViewerMetadata } from './models/viewer-metadata.model';
import { DicomRendererComponent } from './components/dicom-renderer/dicom-renderer.component';
import { ImagePickerComponent } from './components/image-picker/image-picker';

@Component({
  selector: 'app-root',
  imports: [
    RouterOutlet,
    DicomTreeComponent,
    DicomRendererComponent,
    MatSidenavModule,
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
