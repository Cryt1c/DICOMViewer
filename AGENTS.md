# AGENTS.md — DICOMViewer

## Quick start

```sh
npm install
nx run dicom-viewer:serve-all    # dev server at localhost:4200 (Angular + WASM watch)
nx run dicom-viewer:build        # production build (also builds WASM first)
nx run dicom-viewer:test         # run Angular tests (Jasmine/Karma/Chrome)
npx nx run dicom-viewer:format   # format: prettier --write apps/dicom-viewer/src/**/*.{ts,html,css,scss}
```

- Use the dev build during development: `nx run dicom-viewer:serve-all` (dev server at localhost:4200 with WASM watch). Only run the production build when explicitly needed (e.g. deployment).

## Prerequisites

- Rust 1.86+, `wasm-pack` installed, Node.js
- The repo is self-contained: all DICOM processing (parsing, decoding, volume assembly) happens in `dicom-viewer-rs`. There is no external local-path crate dependency anymore (the former `dicom-volume` sibling dependency was removed; its `Volume` struct lives in `src/image_repository.rs`).

## Architecture

- **Nx monorepo** with two projects:
  - `dicom-viewer` — Angular 22 app (standalone components, signals, no NgModules)
  - `dicom-viewer-rs` — Rust WASM library (wasm-bindgen, compiled via wasm-pack)
- Angular build **depends on** WASM build (`"dependsOn": ["dicom-viewer-rs:build"]`). Build order is automatic via Nx.
- **No backend** — all DICOM processing happens client-side in WASM. No data leaves the device.
- **Rendering is Cornerstone3D** (`@cornerstonejs/core` + `@cornerstonejs/tools`). The WASM side only parses DICOM files, assembles one 3D `Volume` per series (sorted by `ImagePositionPatient`, grouped per acquisition), and serves raw `u16` slice data plus geometry to JS. All slice rendering, MPR slicing, window/level and interaction happen on the GPU via Cornerstone volume viewports.

## Loading pipeline (worker pool)

- `DecodePoolService` (`apps/dicom-viewer/src/app/services/decode-pool.service.ts`) manages a **pull-based pool of decode workers** — each worker (`apps/dicom-viewer/src/app/workers/decode.worker.ts`) reads, parses and decodes one file at a time and asks for the next when done, so uneven file costs self-balance.
- The WASM module is compiled **once on the main thread** (`WebAssembly.compileStreaming`) and the compiled artifact is handed to every worker via `postMessage`, so it is never re-compiled.
- Files entering the pipeline are pre-filtered by the `DICM` magic at offset 128 (`filterDicomFiles`), so non-DICOM files in folder drops don't pollute the failure count.
- Results flow back as `{ meta, pixels }` per file — the raw un-windowed `u16` frame plus geometry/hierarchy tags — and are assembled on the main thread via `dicomViewer.begin_read()` / `add_processed_file()` / `finish_read()`. A first progressive-loading implementation (`progress_read` + renderer reload-on-growth) was reverted: reloading a live volume turned out to be the hard part (stale image-cache frames, volumeId reuse, frozen loads); if progressive loading is revisited, feed frames into an already-created Cornerstone streaming volume instead.
- The worker pool is the only loading path; the single-threaded baseline (`processSequential` and its toggle, plus the WASM-side single-shot `read_files`) has been removed.
- Ranked further improvements live in `todos.md`.

## WASM <-> Angular boundary

- Public API re-exported at `libs/dicom-viewer-rs/public-api.ts`:
  ```ts
  import { DicomViewer, initDicomViewerRs, parse_file } from '../../../../libs/dicom-viewer-rs/public-api';
  ```
- `DicomViewer` is a `#[wasm_bindgen]` Rust struct. All exported methods are synchronous (parse + slice serving), so no call serialization/queue is needed.
- New series flow: worker pool decode → `begin_read`/`add_processed_file`/`finish_read` → `get_dicom_hierarchy`/`get_metadata` → tree selection → `set_current_series_instance_uid` → the Cornerstone integration calls `get_series_info` and `get_slice` through the custom `wasmdicom:` image loader (`apps/dicom-viewer/src/app/services/wasmdicom-image-loader.ts`).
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
- The `build-deploy` target runs: `nx run dicom-viewer:build && nx run dicom-viewer:deploy -- --base-href=https://cryt1c.github.io/DICOMViewer/ --add=true`. The `--add=true` is required so the main deploy does not delete the PR preview directories on the `gh-pages` branch.
- PR previews: `.github/workflows/pr-preview.yml` builds and deploys every PR from a branch in this repo to `https://cryt1c.github.io/DICOMViewer/<PR-number>/` (fork PRs only build, no deploy). The preview directory is removed automatically when the PR closes.
- All deploys commit to the `gh-pages` branch (root = main site, numeric directories = PR previews) and are serialized via the shared `pages-deploy` concurrency group.

## Testing

- Only run tests if explicitly requested — never run them automatically after changes.
- Jasmine + Karma with Chrome. Tests use `TestBed.configureTestingModule({ imports: [AppComponent] })` pattern for standalone components.
- Single run mode (`singleRun: true`). Coverage output to `./coverage/`.

## Roadmap (unimplemented)

Segmentation (MedSAM), progressive image loading, adding more files to hierarchy, 3D/MPR improvements — tracked and ranked in `todos.md`.
