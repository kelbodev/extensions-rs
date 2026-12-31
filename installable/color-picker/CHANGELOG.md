# Changelog

All notable changes to the `color-picker` extension. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/); releases are tagged `color-picker@<version>`.

## [Unreleased]

## [3.3.0] - 2026-12-31

### Changed
- Requests go on the page's WebSocket (`"transport": { "ws": true }`, Kelbo 3.0.0-beta.5): faster than a request each, and they no longer take the browser's connections. With an older Kelbo, or when the WebSocket cannot be opened, they go over HTTP as before.

## [3.2.0] - 2026-12-28

### Changed

- A click on a shade, a harmony or a palette color selects it without changing the main color, so the shades and harmonies stay those of the starting color: the selected color is shown above the tabs with its formats to copy and "Use as main color" to adopt it (as in the native version 3.0.0, withdrawn).

## [3.1.0] - 2026-12-27

### Changed

- Back to the web interface of 2.0.0: the native interface of the later versions is withdrawn, it did not keep all the features.

## [3.0.1] - 2026-12-27

### Added
- Eyedropper button next to the color field: picks a color from anywhere on the screen (core action `eyedropper`, Kelbo 3.0.0-alpha.9) and shows it as the selected color, the main color does not change; "Use as main" takes it. Requires `kelbo3 >=3.0.0-alpha.9`.

## [3.0.0] - 2026-12-26

### Changed
- **Native interface of Kelbo 3.** The section and the widget are described in `ui.json` and `widget.json` instead of the web page (`view.html`, `view.js`, `style.css`, `widget.js` removed). The color is chosen with sliders (hue, saturation, brightness, transparency, each track drawn with its colors) or written as HEX, `rgb()`, `hsl()`, `oklch()` or a CSS name; the formats are copied with a click; recent colors; tabs Shades (50–950 and harmonies), Contrast (sample text on the chosen background, WCAG levels, the nearest color that passes AA), Palettes (add the current color, remove one, copy as CSS variables, rename or move, delete) and Project (the colors found in the files, saved as a palette). The color math of `view.js` is now in Rust (`src/native.rs`), with the same results. Widget: the project's colors and palettes, a click copies. Routes `/native/view`, `/native/palettes`, `/native/scan`, `/native/widget`, `POST /native/:op`. Requires `kelbo3 >=3.0.0-alpha.8`.
- A click on a shade, a harmony or a palette color selects it without changing the main color, so the shades and harmonies stay those of the starting color: the selected color is shown above the tabs with its formats to copy and "Use as main color" to adopt it.
- Reduced compared with the web page: no saturation/brightness square (two sliders instead) and no eyedropper yet (the web one was the browser's EyeDropper API); recent colors are kept while Kelbo runs, not between restarts.

## [2.0.0] - 2026-12-25

### Changed
- **Kelbo 3 only.** The backend is rewritten in Rust (`src/main.rs`, executable `kelbo-color-picker`, downloaded by Kelbo 3 from the release of the tag): same routes, answers (JSON key order included), errors, MCP tools, `colorPalettes` section (rules and merge on import), project links and colour scan of a project's files as 1.1.0, compared request by request on a project with every kind of colour and file the scan knows. The colour math of the panel stays in `view.js`. Kelbo 2 keeps installing 1.1.0.

## [1.1.0] - 2026-12-23

### Added
- **Color asked by another extension**: opened with `{ color, use: { from, token, label } }` (the Editor does it with *Open in the Color picker* on a color of a style sheet) it shows *Pick the color for …* with a **Use** button, which sends the color back with the bus event `color-picker:use` (`{ token, color }`, `color: null` when cancelled) and returns to that section.

## [1.0.0] - 2026-11-13

### Added
- **Color picker** in the right bar (Kelbo 2.31 positions; it can be moved to a tab or the header): saturation/brightness square (also with the arrow keys), hue and transparency sliders, a field that reads HEX, `rgb()`, `hsl()`, `oklch()` and CSS color names, and the browser's **eyedropper** to pick any pixel of the screen (Chrome, Edge).
- **Formats to copy**: HEX, RGB, HSL, OKLCH and a CSS variable, each with its copy button; the colors picked or copied stay in the **recent** list (in this browser).
- **Shades 50–950** of the color in OKLCH (same hue, lightness like the Tailwind scales, chroma kept inside sRGB), with the color itself on its nearest step; copy as CSS variables or save as a palette. **Harmonies**: complementary, analogous, triadic, split complementary, tetradic.
- **Contrast** (WCAG 2): text on a chosen background with a live sample, the ratio, AA/AAA for normal and large text and for components, and the closest color with the same hue that passes AA.
- **Palettes** saved in `config.json` (`colorPalettes`), general or of a project, with an *Export* checkbox (merge import adds the new ones): add the current color, remove colors, rename, move to a project, copy as CSS variables. A project's palettes are listed among its links in the Projects panel.
- **Colors of a project**: the colors written in its files (CSS, SCSS, Less, HTML, templates, components, JSON, SVG; `node_modules`, `dist`, builds and minified files left out), most used first, with the CSS/SCSS/Less variables that define them and the files and lines where they appear; save them as a palette.
- **Dashboard widget** with the project's colors and palettes (a click copies the color), **MCP tools** `color_picker_palettes` and `color_picker_project_colors` (read-only).
