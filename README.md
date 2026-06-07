# Whiteboard

A high-performance, vector-based whiteboard and document-annotation engine written in Rust. The engine is the product; the UI is a replaceable client. PDF, ML inference, tablet, and web frontends are explicitly designed for but not yet implemented.

---

## Quick start

Requires a stable Rust toolchain.

```bash
cargo run        # launch the desktop app
cargo build      # build all crates
cargo test       # run unit tests
```

---

## Controls

| Action | Input |
|---|---|
| Draw | **Pen** tool + left drag |
| Erase whole strokes | **P** or **S** → Eraser tool, left drag |
| Insert equals sign | **E** — places a `=` at the cursor and runs recognition |
| Lasso select | **L** → draw a loop; drag inside to **move**, drag corner handle to **scale**, **Delete/Backspace** to remove |
| Pan | **H** (Hand tool) + left drag, or middle-button drag anywhere |
| Scroll | Mouse wheel — pans vertically |
| Zoom | **Ctrl + mouse wheel** (20 % – 200 %) |
| Undo / Redo | **Ctrl+Z** / **Ctrl+Y** or **Ctrl+Shift+Z** |
| Clear canvas | Toolbar **Clear** |
| Save / Load | Toolbar buttons — reads/writes `whiteboard_document.json` in the working directory |

---

## Shape recognition

Recognition runs on raw vector stroke data (never pixels) after every stroke commit.

### Equals sign (`=`)
Two consecutive mostly-horizontal strokes of similar length, stacked one above the other, whose combined bounding box is roughly 1:2 (height:width), are detected as an equals sign. When detected:
- A **content box** (blue outline) is drawn around every stroke written since the last `=` or line break.
- Boxes accumulate — writing `a + b = c + d =` produces two independent boxes.
- Pressing **E** inserts a synthetic `=` at the cursor position and triggers the same detection immediately.

Tunable thresholds (`EqualsConfig` in `whiteboard-ml`):

| Parameter | Default | Meaning |
|---|---|---|
| `max_slope` | 0.50 (≈27°) | Maximum `\|dy/dx\|` for a bar to count as horizontal |
| `max_height_ratio` | 0.40 | Max bow height relative to bar width |
| `min_length_ratio` | 0.30 | Shorter bar must be ≥ 30 % of longer bar's width |
| `min_x_overlap_ratio` | 0.25 | Bars must overlap horizontally by ≥ 25 % |
| `min_aspect` | 0.15 | Combined box height:width lower bound |
| `max_aspect` | 0.90 | Combined box height:width upper bound |

Strokes left of the `=` and strokes right of it are boxed separately. If the very next stroke after an `=` lands between the bars, that detection is revoked.

### Line break
When a new stroke's top edge lands ≥ `max(0.25 × line_height, 8 world units)` below the current line's bottom edge, a line break is detected and a content box is drawn around the completed line. Equals-sign bars are never misread as a line break.

### Mathpix recognition & rendering
Each finalized content box is sent to the [Mathpix v3/strokes](https://docs.mathpix.com/#process-strokes) API on a background thread (set `MATHPIX_APP_ID` and `MATHPIX_APP_KEY`; recognition is skipped if unset). On success the handwriting is removed and replaced by the **typeset math**:

- Mathpix returns LaTeX **and** a rendered SVG (`data_options.include_svg`).
- The SVG is parsed into a vector tree **once** (cached, keyed by LaTeX source).
- That tree is rasterized to a texture only when its on-screen pixel size changes — i.e. on zoom, never during panning or ordinary redraws — so the result stays crisp at any scale.
- The cache is invalidated only when the LaTeX source changes.

The HTTP integration lives behind the `mathpix` cargo feature (on by default for the desktop app, off for the GUI-free crates).

---

## Workspace layout

```
whiteboard_interface/
├── Cargo.toml
└── crates/
    ├── whiteboard-core        # geometry, camera, strokes, input, undo/redo  (no GUI)
    ├── whiteboard-document    # scene graph, engine, persistence              (no GUI)
    ├── whiteboard-renderer    # culling + world→screen frame building         (no GUI)
    ├── whiteboard-pdf         # stub: PDF interfaces                          (no GUI)
    ├── whiteboard-ml          # shape/line recognition over raw stroke data   (no GUI)
    └── desktop-app            # egui/eframe frontend (only GUI crate)
```

Dependency direction — UI depends on engine, never the reverse:

```
desktop-app ──► whiteboard-renderer ──► whiteboard-document ──► whiteboard-core
            └──► whiteboard-ml ────────────────────────────────► whiteboard-core
```

---

## Architecture

### Engine first, UI as a thin client
All state and behavior live in the engine crates. The frontend (`desktop-app`) translates egui events into device-neutral `InputEvent`s, calls the engine's command surface, and paints the renderer's output. It holds no stroke, camera, history, or recognition logic. Replacing egui with another frontend means rewriting only that crate.

### Vector strokes in world coordinates
Stroke points are stored only in **world space**. `Camera` is the single source of truth for the world↔screen transform:

```
screen = (world − camera.position) × zoom + viewport.center()
world  = (screen − viewport.center()) / zoom + camera.position
```

Documents are independent of zoom level, window size, and display DPI.

### Undo/redo as reversible operations
A generic `Command` trait and `History<C>` live in `whiteboard-core`. Concrete `DocumentCommand`s move node ownership between the command and the scene rather than cloning, keeping undo O(1) in memory. Modeling edits as operations also lays groundwork for future collaboration.

### Scene graph
`Scene` holds an ordered list of `SceneNode { id, content }`. `NodeContent` is `#[non_exhaustive]` with a `Stroke` variant today. Image, PDF-page, and annotation variants can be added without breaking existing match sites or the on-disk format.

### Recognition pipeline
`whiteboard-ml` exposes a `Recognizer` trait whose implementations read `&[Stroke]` directly. `Engine::run_detectors` is called after every stroke commit and after synthetic equals insertion. Equals detection takes priority; line detection only runs when no equals pair is found, preventing the Y gap between bars from being misread as a line break. Completed groups accumulate in `Engine::content_boxes()` as `ContentBox { bounds: Rect }` values — the same type for both sources — and the frontend draws them in a single pass.

### Rendering
`whiteboard-renderer` culls nodes outside the visible world rect and transforms only on-screen geometry into screen-space polylines. Cost scales with what's visible, not total stroke count. `dev` builds compile dependencies at `opt-level = 2` for smooth interaction.

### Persistence
`Document` carries a `format_version`. `from_json` rejects documents written by a newer version. Fields use `#[serde(default)]` for forward compatibility with older saves.

---

## Future work

- **PDF** — `whiteboard-pdf` will add a `PdfPagePlacement` scene node so strokes and annotations overlay PDF pages naturally in world space.
- **ML inference** — ONNX-backed handwriting, math, and shape recognition behind the `Recognizer` trait, running off the hot path. Raw stroke pressure data is already preserved.
- **Tablet / stylus** — `PointerDevice::Pen` and pressure-aware `StrokePoint` are already in the engine; only the frontend event translation is missing.
- **WASM / web** — all engine crates avoid OS-specific APIs and are positioned to compile for `wasm32`.
- **Collaboration** — edits are already modeled as operations (`DocumentCommand`), the foundation for an OT or CRDT layer.
