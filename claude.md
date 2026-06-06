# CLAUDE.md

## Project Overview

This project is a high-performance whiteboard and document annotation application.

The application will eventually support:

* Local ML inference
* AI-assisted document understanding
* PDF viewing and annotation
* Handwriting recognition
* Mathematical expression recognition
* Future tablet support
* Future collaborative editing

The project is being optimized for architecture and performance first. UI polish can be improved later.

---

# Core Principles

## Engine First

The Rust core is the product.

The UI is a client of the core.

Business logic, document structures, rendering data, storage, recognition, and synchronization logic must not depend on the UI framework.

The application should be structured so that egui can eventually be replaced by another frontend without modifying the core engine.

---

## Vector-Based Everything

Never store drawings as pixels.

All pen input should be stored as vector strokes.

Example:

```rust
pub struct Stroke {
    pub id: StrokeId,
    pub points: Vec<Point>,
    pub width: f32,
}
```

Future ML systems will require access to raw stroke data.

---

## Performance Requirements

Prioritize:

1. Low input latency
2. Smooth panning
3. Smooth zooming
4. Fast document loading
5. Efficient memory usage

The application should remain responsive with:

* Thousands of strokes
* Large PDFs
* Background ML inference

Avoid unnecessary allocations in hot rendering paths.

---

## Future Features To Design For


### ML Support

Future ML features include:

* Handwriting recognition
* Math recognition
* Shape recognition
* Diagram understanding
* Document question answering

Design document structures so recognition engines can access raw stroke data.

### Collaboration

Future collaboration support is expected.

Document changes should be represented as operations rather than direct mutations whenever practical.

---

# Preferred Architecture

```text
workspace/
├── whiteboard-core
│
├── whiteboard-document
│
├── whiteboard-renderer
│
├── whiteboard-pdf
│
├── whiteboard-ml
│
└── desktop-app
```

---

## whiteboard-core

Contains:

* Geometry
* Camera
* Stroke data
* Undo/redo
* Commands
* Shared types

No UI dependencies.

---

## whiteboard-document

Contains:

* Document model
* Scene graph
* Serialization
* Persistence

No UI dependencies.

---

## whiteboard-renderer

Contains:

* Rendering abstractions
* Stroke tessellation
* Viewport calculations
* Coordinate transforms

No UI dependencies.

---

## whiteboard-pdf

Contains:

* PDF loading
* PDF rendering
* PDF caching

Initially stubbed.

---

## whiteboard-ml

Contains:

* Recognition interfaces
* ONNX integration
* Model loading
* Background inference

Initially stubbed.

---

## desktop-app

Contains:

* egui frontend
* Toolbar
* Menus
* Keyboard shortcuts

This crate should contain as little business logic as possible.

---

# Coding Standards

## Rust

* Idiomatic Rust
* No unsafe unless absolutely necessary
* Strong typing preferred
* Favor composition over inheritance-style patterns

## Documentation

Public types should have documentation comments.

Complex algorithms should include explanations.

## Error Handling

Avoid panic-driven control flow.

Use Result types appropriately.

---

# Rendering Requirements

The canvas should operate in world coordinates.

Never store screen-space coordinates in document data.

Support:

* Pan
* Zoom


# Future Platform Requirements

The architecture must support future deployment to:

- Windows
- macOS
- Linux
- WebAssembly (WASM)

# Requirements:

- whiteboard-core must have no GUI dependencies.
- whiteboard-document must have no GUI dependencies.
- whiteboard-renderer must have no GUI dependencies.
- Platform-specific code must be isolated in frontend crates.
- All document and geometry types must be serializable.
- Avoid OS-specific APIs in core crates.
- Design crate boundaries so core crates can eventually compile for wasm32 targets.