# Changelog

All notable changes to the `documents` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `documents@<version>`.

## [Unreleased]

## [1.1.0] - 2027-01-01

### Changed
- Search finds a document when it has all the words anywhere: in different pages, sheets or slides, or some in its name, path or description and the others in its text; every word matches as a prefix, in any order (before, the words had to be in the same part, and only the last one was a prefix).
- Kelbo dialogs instead of the browser's for the name of a new folder, renaming and every confirmation (Enter confirms, Esc cancels).

## [1.0.1] - 2027-01-01

### Fixed
- A document whose file changed or moved is shown as being indexed in the list too, from the moment the change is seen until it is indexed again (the list kept the old state until the indexing started, and the detail already said otherwise).

## [1.0.0] - 2026-12-31

### Added
- First version, Kelbo 3 only (an executable in Rust; requests on the page's WebSocket). Not exported: everything is in an SQLite database in the extension's data folder, nothing in `config.json`.
- A "General" space and one per project, with virtual folders (nested, renamed and moved by dragging) holding links to files on disk, never copies. The same file can be linked in several folders. Files inside a project are linked relative to the project folder.
- Kelbo's own file browser (the backend's file system, WSL included): `/` on Unix, the drive letters on Windows, shortcuts to the project folder and home, hidden files on request. Files picked one by one, or a whole folder whose subfolders become virtual folders.
- Markdown, text, PDF, Word (`.docx`), Excel (`.xlsx`, `.xlsm`, `.xls`, `.ods`), PowerPoint (`.pptx`) and images (PNG, JPEG, GIF, WebP, SVG).
- Text extracted in a separate process (with a time limit) and indexed with SQLite FTS5: search with snippets, accents ignored, prefixes, the page, sheet or slide of each hit, in one space or in all of them. Files are read again when they change.
- A description per link, searched with the text, so images and scanned documents can be found.
- Previews: Markdown (HTML in the text shown as text, relative images), text, PDF (pdf.js), Word (docx-preview), sheets and slides from the extracted text, images. "Open with the system app" (from WSL, with Explorer on the Windows side).
- Editing of Markdown and text files, keeping their encoding (UTF-8, UTF-16, Windows-1252) and line endings, refused if the file changed on disk meanwhile.
- Files moved or renamed: shown as missing, with the files of the same content or name in the project proposed for relinking.
