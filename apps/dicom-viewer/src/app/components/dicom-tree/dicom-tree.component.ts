import {
  ChangeDetectionStrategy,
  Component,
  computed,
  EventEmitter,
  Input,
  Output,
  Signal,
  ViewChild,
} from '@angular/core';
import { CommonModule } from '@angular/common';
import { MatTree, MatTreeModule } from '@angular/material/tree';
import { MatIconModule } from '@angular/material/icon';
import { MatButtonModule } from '@angular/material/button';
import {
  DicomHierarchy,
  Instance,
  Patient,
  Serie,
  Study,
} from '../../models/dicom-hierarchy.model';
import { ViewerMetadata } from '../../models/viewer-metadata.model';

interface DicomNode {
  label: string;
  key: string;
  type: string;
  children?: DicomNode[];
  /** Instance count of an acquisition group, used for smart selection. */
  instanceCount?: number;
}

@Component({
  selector: 'dicom-tree',
  imports: [CommonModule, MatTreeModule, MatIconModule, MatButtonModule],
  templateUrl: './dicom-tree.component.html',
  styleUrl: './dicom-tree.component.scss',
  changeDetection: ChangeDetectionStrategy.OnPush,
})
export class DicomTreeComponent {
  @Input({ required: true }) dicomHierarchy!: Signal<DicomHierarchy | null>;
  @Input({ required: true }) metaData!: Signal<ViewerMetadata | null>;
  @Output() setSeriesFilter = new EventEmitter<string>();
  @ViewChild(MatTree) tree!: MatTree<DicomNode>;
  selectedKey = computed(() => {
    const metaData = this.metaData();
    if (!metaData) {
      return null;
    }
    return metaData.currentSeriesInstanceUid;
  });

  data = computed<DicomNode[]>(() => {
    const dicomHierarchy = this.dicomHierarchy();
    if (!dicomHierarchy?.patients) {
      return [];
    }
    const dicomNodes = Array.from(
      dicomHierarchy?.patients.entries(),
      ([key, value]: [string, Patient]): DicomNode => {
        return {
          label: `${key}`,
          key: key,
          type: 'Patient',
          children: Array.from(
            value.studies.entries(),
            ([studyKey, studyValue]: [string, Study]): DicomNode => {
              return {
                label: studyValue.study_description || studyKey,
                key: studyKey,
                type: 'Study',
                children: Array.from(
                  studyValue?.series.entries(),
                  ([seriesKey, seriesValue]: [string, Serie]): DicomNode => {
                    // Group instances by acquisition number
                    const acquisitionGroups = new Map<string, Instance[]>();

                    seriesValue.instances.forEach((instance) => {
                      const acqNum =
                        instance.acquisition_number !== undefined
                          ? String(instance.acquisition_number)
                          : 'Unknown';
                      if (!acquisitionGroups.has(acqNum)) {
                        acquisitionGroups.set(acqNum, []);
                      }
                      acquisitionGroups.get(acqNum)?.push(instance);
                    });

                    const label = `${seriesValue.series_date ?? ''} ${
                      seriesValue.series_time ?? ''
                    } ${seriesValue.modality ?? ''} ${
                      seriesValue.body_part_examined ?? ''
                    }`;

                    // If multiple acquisition numbers exist, create sub-nodes
                    if (acquisitionGroups.size > 1) {
                      return {
                        label,
                        key: seriesKey,
                        type: 'Series',
                        children: Array.from(acquisitionGroups.keys())
                          .sort((acqKeyA, acqKeyB) => {
                            return Number(acqKeyA) - Number(acqKeyB);
                          })
                          .map((acqKey): DicomNode => {
                            return {
                              label: `Acquisition ${acqKey}`,
                              key: `${seriesKey}_acq_${acqKey}`,
                              type: 'Acquisition',
                              instanceCount:
                                acquisitionGroups.get(acqKey)?.length ?? 0,
                              children: [],
                            };
                          }),
                      };
                    } else {
                      // Single acquisition or no acquisition number
                      return {
                        label,
                        key: seriesKey,
                        type: 'Series',
                        children: [],
                      };
                    }
                  }
                ),
              };
            }
          ),
        };
      }
    );
    setTimeout(() => {
      this.tree?.expandAll();
    });
    return dicomNodes;
  });

  handleNodeClick(node: DicomNode): void {
    const seriesKey = this.firstSeriesKey(node);
    if (seriesKey) {
      this.setSeriesFilter.emit(seriesKey);
    }
  }

  /**
   * Resolves a clicked node to the key of the volume to display.
   *
   * Series and acquisition nodes carry a volume key directly; patient and
   * study nodes resolve to their first descendant series, so clicking them
   * selects something renderable instead of passing an invalid key that
   * would silently leave the previous series on screen.
   *
   * A series with multiple acquisition groups resolves to the group with
   * the most instances: the first acquisition is usually a single-slice
   * scout, not the diagnostic stack.
   */
  private firstSeriesKey(node: DicomNode): string | null {
    if (node.type === 'Acquisition') {
      return node.key;
    }
    if (node.type === 'Series') {
      const acquisitions = node.children ?? [];
      if (acquisitions.length > 1) {
        const main = acquisitions.reduce((a, b) =>
          (b.instanceCount ?? 0) > (a.instanceCount ?? 0) ? b : a
        );
        return main.key;
      }
      return node.key;
    }
    for (const child of node.children ?? []) {
      const key = this.firstSeriesKey(child);
      if (key) {
        return key;
      }
    }
    return null;
  }

  /** Material icon name for each node type, shown before the label. */
  iconFor(node: DicomNode): string {
    switch (node.type) {
      case 'Patient':
        return 'person';
      case 'Study':
        return 'folder_shared';
      case 'Series':
        return 'view_module';
      case 'Acquisition':
        return 'layers';
      default:
        return 'description';
    }
  }

  childrenAccessor = (node: DicomNode) => node.children ?? [];

  hasChild = (_: number, node: DicomNode) =>
    !!node.children && node.children.length > 0;
}
