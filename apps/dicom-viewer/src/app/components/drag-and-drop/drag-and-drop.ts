import { Component, EventEmitter, Input, Output, signal } from '@angular/core';
import { CommonModule } from '@angular/common';

/**
 * Recursively collects the files of a drop event. Handles plain files,
 * directory entries (webkit) and directory handles (File System Access
 * API), so dropping a folder loads every DICOM file inside it.
 *
 * Must be called synchronously from the drop handler: DataTransferItem
 * entries become invalid once the caller awaits.
 */
export async function collectDroppedFiles(
  items: DataTransferItemList
): Promise<File[]> {
  const supportsFileSystemAccessAPI =
    'getAsFileSystemHandle' in DataTransferItem.prototype;
  const supportsWebkitGetAsEntry =
    'webkitGetAsEntry' in DataTransferItem.prototype;

  const entries = Array.from(items)
    .filter(item => item.kind === 'file')
    .map(item =>
      supportsFileSystemAccessAPI
        ? (item as any).getAsFileSystemHandle()
        : supportsWebkitGetAsEntry
          ? (item as any).webkitGetAsEntry()
          : item.getAsFile()
    );

  const files: File[] = [];
  for (const entry of entries) {
    await collectFiles(await entry, files);
  }
  return files;
}

async function collectFiles(handle: any, files: File[]): Promise<void> {
  if (!handle) {
    return;
  }
  if (handle instanceof File) {
    files.push(handle);
  } else if (handle.kind === 'directory' || handle.isDirectory) {
    await collectDirectory(handle, files);
  } else if (handle.kind === 'file' || handle.isFile) {
    files.push(await getFile(handle));
  }
}

async function getFile(handle: any): Promise<File> {
  if (typeof handle.getFile === 'function') {
    return handle.getFile();
  }
  return new Promise<File>((resolve, reject) => handle.file(resolve, reject));
}

async function collectDirectory(dir: any, files: File[]): Promise<void> {
  if (typeof dir.values === 'function') {
    // FileSystemDirectoryHandle: async iterator over entries.
    for await (const entry of dir.values()) {
      await collectFiles(entry, files);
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
        await collectFiles(entry, files);
      }
    } while (batch.length > 0);
  }
}

/**
 * Drop area for DICOM files and folders. The visual content is projected
 * (`<ng-content>`), so the same component serves the large empty-state
 * hero and the compact toolbar row.
 */
@Component({
  selector: 'drag-and-drop',
  imports: [CommonModule],
  templateUrl: './drag-and-drop.html',
  styleUrl: './drag-and-drop.css',
  host: {
    '[class.drag-over]': 'isDragOver()',
    '(dragover)': 'onDragOver($event)',
    '(dragleave)': 'onDragLeave()',
    '(drop)': 'onDrop($event)',
  },
})
export class DragAndDropComponent {
  isDragOver = signal(false);
  /** When true the area ignores drops (e.g. while a load is running). */
  @Input() disabled = false;

  @Output() handleFiles = new EventEmitter<File[]>();

  onDragOver(event: DragEvent) {
    event.preventDefault();
    if (!this.disabled) {
      this.isDragOver.set(true);
    }
  }

  onDragLeave() {
    this.isDragOver.set(false);
  }

  async onDrop(event: DragEvent) {
    event.preventDefault();
    this.isDragOver.set(false);
    if (this.disabled || !event.dataTransfer) {
      return;
    }
    this.handleFiles.emit(await collectDroppedFiles(event.dataTransfer.items));
  }
}
