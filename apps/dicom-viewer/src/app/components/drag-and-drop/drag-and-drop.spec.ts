import { ComponentFixture, TestBed } from '@angular/core/testing';
import { DragAndDropComponent } from './drag-and-drop';

describe('DragAndDropComponent', () => {
  let component: DragAndDropComponent;
  let fixture: ComponentFixture<DragAndDropComponent>;

  beforeEach(async () => {
    await TestBed.configureTestingModule({
      imports: [DragAndDropComponent],
    }).compileComponents();

    fixture = TestBed.createComponent(DragAndDropComponent);
    component = fixture.componentInstance;
    fixture.detectChanges();
  });

  it('should create', () => {
    expect(component).toBeTruthy();
  });

  it('should collect files from a directory via FileSystemAccess handle', async () => {
    const files: File[] = [];
    const fileHandle = {
      kind: 'file',
      name: 'slice.dcm',
      getFile: () => Promise.resolve(new File([], 'slice.dcm')),
    };
    const dirHandle = {
      kind: 'directory',
      name: 'study',
      values: async function* () {
        yield fileHandle;
      },
    };

    await (component as any).collectFiles(dirHandle, files);

    expect(files.length).toBe(1);
    expect(files[0].name).toBe('slice.dcm');
  });

  it('should collect files from a directory via webkit entry API', async () => {
    const files: File[] = [];
    const fileEntry = {
      isFile: true,
      name: 'a.dcm',
      file: (resolve: (f: File) => void) => resolve(new File([], 'a.dcm')),
    };
    let readCalls = 0;
    const dirEntry = {
      isDirectory: true,
      name: 'dir',
      createReader: () => ({
        readEntries: (resolve: (entries: unknown[]) => void) =>
          resolve(readCalls++ === 0 ? [fileEntry] : []),
      }),
    };

    await (component as any).collectFiles(dirEntry, files);

    expect(readCalls).toBe(2);
    expect(files.length).toBe(1);
    expect(files[0].name).toBe('a.dcm');
  });

  it('should ignore unknown/empty handles', async () => {
    const files: File[] = [];
    await (component as any).collectFiles(null, files);
    await (component as any).collectFiles(undefined, files);
    expect(files.length).toBe(0);
  });

  it('should emit files of a dropped directory', async () => {
    const emitted: File[][] = [];
    component.handleFiles.subscribe(f => emitted.push(f));

    const inner = {
      kind: 'file',
      name: 'x.dcm',
      getFile: () => Promise.resolve(new File([], 'x.dcm')),
    };
    const dirHandle = {
      kind: 'directory',
      name: 'study',
      values: async function* () {
        yield inner;
      },
    };
    const event = {
      preventDefault: () => {},
      dataTransfer: {
        items: [
          {
            kind: 'file',
            getAsFileSystemHandle: () => Promise.resolve(dirHandle),
          },
        ],
      },
    } as unknown as DragEvent;

    await component.onDrop(event);

    expect(emitted.length).toBe(1);
    expect(emitted[0].length).toBe(1);
    expect(emitted[0][0].name).toBe('x.dcm');
  });
});
