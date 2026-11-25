# AGENTS.md — DICOMViewer

## Quick start

```sh
npm install
nx run dicom-viewer:serve-all    # dev server at localhost:4200 (Angular + WASM watch)
nx run dicom-viewer:build        # production build (also builds WASM first)
nx run dicom-viewer:test         # run Angular tests (Jasmine/Karma/Chrome)
npx nx run dicom-viewer:format   # format: prettier --write apps/dicom-viewer/src/**/*.{ts,html,css,scss}
```

## Prerequisites

- Rust 1.86+, `wasm-pack` installed, Node.js
- `dicom-volume` is a **local path dependency** at `../../../dicom-volume` (sibling directory of repo root). Not published to crates.io.

## Architecture

- **Nx monorepo** with two projects:
  - `dicom-viewer` — Angular app (standalone components, signals, no NgModules)
  - `dicom-viewer-rs` — Rust WASM library (wasm-bindgen, compiled via wasm-pack)
- Angular build **depends on** WASM build (`"dependsOn": ["dicom-viewer-rs:build"]`). Build order is automatic via Nx.
- **No backend** — all DICOM processing happens client-side in WASM. No data leaves the device.
- **Rendering is Cornerstone3D** (`@cornerstonejs/core` + `@cornerstonejs/tools`). The WASM side only parses DICOM files, assembles one 3D `Volume` per series (sorted by `ImagePositionPatient`, grouped per acquisition), and serves raw `u16` slice data plus geometry to JS. All slice rendering, MPR slicing, window/level and interaction happen on the GPU via Cornerstone volume viewports.

## WASM <-> Angular boundary

- Public API re-exported at `libs/dicom-viewer-rs/public-api.ts`:
  ```ts
  import { DicomViewer, initDicomViewerRs } from '../../../../libs/dicom-viewer-rs/public-api';
  ```
- `DicomViewer` is a `#[wasm_bindgen]` Rust struct. All exported methods are synchronous (parse + slice serving), so no call serialization/queue is needed.
- New series flow: `read_files` → `get_dicom_hierarchy`/`get_metadata` → tree selection → `set_current_series_instance_uid` → the Cornerstone integration calls `get_series_info` and `get_slice` through the custom `wasmdicom:` image loader (`apps/dicom-viewer/src/app/services/wasmdicom-image-loader.ts`).
- `get_slice` returns raw un-windowed `u16` pixels as a `Uint16Array` (feet-to-head order, index inverted against the volume's descending sort). Cornerstone applies VOI LUT/windowing itself.
- MPR is a 3-viewport grid (axial/coronal/sagittal) sharing one GPU-resident volume in `DicomRendererComponent`, with crosshairs, trackball rotate (Shift+drag), window/level (right-drag), zoom (wheel) and scroll (Ctrl+drag).

## Key conventions

- **Angular Material** with `mat.$cyan-palette`; only `color-scheme: light dark` in `styles.scss`.
- **State management**: Angular signals only (`WritableSignal`, `computed`), no external state library.
- **Notifications** via `MatSnackBar` (injected, not constructor-based).
- **`MatSnackBar`** used with `inject()` pattern, not constructor injection.
- **TypeScript strict mode** enabled (`strict: true` in tsconfig).
- **Code style**: Prettier with tabs=2, single quotes, trailing commas es5, printWidth 80. No ESLint configured.
- **Component styles**: Mostly `.css` (not `.scss`). The Nx generator is configured for `.css` by default.
- **`changeDetection: ChangeDetectionStrategy.OnPush`** on `DicomTreeComponent`.

## Deployment

- CI (GitHub Actions) on push to `main`: builds + deploys to GitHub Pages via `angular-cli-ghpages`.
- The `build-deploy` target runs: `nx run dicom-viewer:build && nx run dicom-viewer:deploy -- --base-href=https://cryt1c.github.io/DICOMViewer/`

## Testing

- Jasmine + Karma with Chrome. Tests use `TestBed.configureTestingModule({ imports: [AppComponent] })` pattern for standalone components.
- Single run mode (`singleRun: true`). Coverage output to `./coverage/`.

## Roadmap (unimplemented)

Segmentation (MedSAM), progressive image loading, adding more files to hierarchy, 3D/MPR improvements.
