import {
  Component,
  ElementRef,
  EventEmitter,
  Output,
  ViewChild,
} from '@angular/core';
import { CommonModule } from '@angular/common';
import { MatIcon } from '@angular/material/icon';

@Component({
  selector: 'drag-and-drop',
  imports: [CommonModule, MatIcon],
  templateUrl: './drag-and-drop.html',
  styleUrl: './drag-and-drop.css',
})
export class DragAndDropComponent {
  supportsFileSystemAccessAPI =
    'getAsFileSystemHandle' in DataTransferItem.prototype;
  supportsWebkitGetAsEntry = 'webkitGetAsEntry' in DataTransferItem.prototype;

  @ViewChild('dragAndDrop') dragAndCrop!: ElementRef;
  @Output() handleFiles = new EventEmitter<File[]>();

  onDragOver(event: DragEvent) {
    event.preventDefault();
  }

  async onDrop(event: DragEvent) {
    event.preventDefault();

    const items = Array.from(event.dataTransfer?.items || []);
    // Resolve handles synchronously per item: DataTransferItem entries
    // become invalid once the handler awaits.
    const fileHandlesPromises = items
      .filter(item => item.kind === 'file')
      .map(item =>
        this.supportsFileSystemAccessAPI
          ? (item as any).getAsFileSystemHandle()
          : this.supportsWebkitGetAsEntry
            ? (item as any).webkitGetAsEntry()
            : item.getAsFile()
      );

    const files: File[] = [];

    for (const handlePromise of fileHandlesPromises) {
      await this.collectFiles(await handlePromise, files);
    }

    this.handleFiles.emit(files);
  }

  private async collectFiles(handle: any, files: File[]): Promise<void> {
    if (!handle) {
      return;
    }
    if (handle instanceof File) {
      files.push(handle);
    } else if (handle.kind === 'directory' || handle.isDirectory) {
      await this.collectDirectory(handle, files);
    } else if (handle.kind === 'file' || handle.isFile) {
      files.push(await this.getFile(handle));
    }
  }

  private async getFile(handle: any): Promise<File> {
    if (typeof handle.getFile === 'function') {
      return handle.getFile();
    }
    return new Promise<File>((resolve, reject) => handle.file(resolve, reject));
  }

  private async collectDirectory(dir: any, files: File[]): Promise<void> {
    if (typeof dir.values === 'function') {
      // FileSystemDirectoryHandle: async iterator over entries.
      for await (const entry of dir.values()) {
        await this.collectFiles(entry, files);
      }
    } else {
      // FileSystemDirectoryEntry: readEntries returns at most 100
      // entries per call, so keep reading until the batch is empty.
      const reader = dir.createReader();
      let batch: any[] = [];
      do {
        batch = await new Promise<any[]>((resolve, reject) =>
          reader.readEntries(resolve, reject)
        );
        for (const entry of batch) {
          await this.collectFiles(entry, files);
        }
      } while (batch.length > 0);
    }
  }
}
