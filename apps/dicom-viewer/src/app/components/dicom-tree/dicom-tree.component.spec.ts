import { ComponentFixture, TestBed } from '@angular/core/testing';
import { signal } from '@angular/core';
import { DicomTreeComponent } from './dicom-tree.component';
import { DicomHierarchy } from '../../models/dicom-hierarchy.model';
import { ViewerMetadata } from '../../models/viewer-metadata.model';

describe('DicomTreeComponent', () => {
  let component: DicomTreeComponent;
  let fixture: ComponentFixture<DicomTreeComponent>;

  beforeEach(async () => {
    await TestBed.configureTestingModule({
      imports: [DicomTreeComponent],
    }).compileComponents();

    fixture = TestBed.createComponent(DicomTreeComponent);
    fixture.componentRef.setInput(
      'dicomHierarchy',
      signal<DicomHierarchy | null>(null)
    );
    fixture.componentRef.setInput(
      'metaData',
      signal<ViewerMetadata | null>(null)
    );
    component = fixture.componentInstance;
    fixture.detectChanges();
  });

  it('should create', () => {
    expect(component).toBeTruthy();
  });
});
