# Tauri + React + Typescript

This template should help get you started developing with Tauri, React and Typescript in Vite.

## Recommended IDE Setup

- [VS Code](https://code.visualstudio.com/) + [Tauri](https://marketplace.visualstudio.com/items?itemName=tauri-apps.tauri-vscode) + [rust-analyzer](https://marketplace.visualstudio.com/items?itemName=rust-lang.rust-analyzer)

## Configuration notes

- `src-tauri/tauri.conf.json`'s `main` window sets `"dragDropEnabled": false` (item 17-5). By default Tauri/wry intercepts OS drag-and-drop at the native layer and the webview never sees `dragenter`/`dragover`/`drop`, which is why `TileSettingsEditor`'s HTML5 drag reordering (`draggable`, `dataTransfer`, `preventDefault()`) worked in jsdom tests but did nothing in the packaged app. `dragDropEnabled` and native file-drop are mutually exclusive per window - turning it off means the `main` window can no longer receive native file-drop events (`onDragDropEvent`/`DragDropEvent`). Nothing in this repo consumes those today. If native file drop is ever wanted in the `main` window, tile reordering must be rewritten on pointer events instead; do not flip this back without doing that rewrite first. Widget windows are unaffected - they are built in Rust via `WebviewWindowBuilder` and do not host this editor.
