# Margin logo: usage guide

**Idea:** a screen outline with the Island hanging from its top edge, and the Ink Red dot inside it.
The mark is built from Margin's own parts: the bar and Island at the screen edge, and the red
signal dot used for active apps and the date.

## Files

| File | Use |
|---|---|
| `margin-mark-ink.svg` | Primary mark on light backgrounds |
| `margin-mark-ink-on-dark.svg` | Primary mark on dark backgrounds |
| `margin-mark-black.svg`, `margin-mark-white.svg` | One-colour (print, embroidery, stamps) |
| `margin-mark-small-*.svg` | Below 32 px: heavier frame, larger notch and dot |
| `margin-lockup-horizontal-*.svg` | Mark + wordmark: README, website header, docs |
| `margin-lockup-stacked-ink.svg` | Square-ish spaces |
| `margin-app-icon.svg`, `.ico`, `png/` | App tile: Ink Solid `#121215`, light mark, red dot. 16-256 px |

All files are outlined paths (no live text, no raster, no filters).

## Colour

| Role | Light surfaces | Dark surfaces |
|---|---|---|
| Mark and wordmark | `#111114` | `#F4F4F6` |
| Dot (and the dot of the "i") | `#E11D48` | `#EF4444` |
| App tile | | `#121215` |

The only colours are Ink neutral and Ink Red. No gradients, shadows or wallpaper-derived tints.
One-colour versions drop the red: the dot stays as a hole in the notch.

## Wordmark

"Margin" is Inter SemiBold (the Ink UI face, SIL OFL) converted to outlines, normal tracking.
The dot of the "i" is Ink Red, echoing the notch dot. Do not retype it with a font.

## Clear space and minimum size

- Clear space: half the notch width (about 1/6 of the mark's width) on every side.
- Mark: 16 px minimum (use the small cut below 32 px). Lockup: 96 px wide minimum.

## Do not

- Recolour the dot, or add more than one red element to the mark.
- Rotate, outline, add shadows, or place on busy imagery.
- Use the main mark under 32 px (use the small cut) or the small cut large (it looks heavy).
- Stretch, or change the frame / notch proportions.

## Status and limits

- Not trademark-searched. Run a search before wide commercial use.
- `margin-app-icon.ico` is the source of `src-tauri/icons/icon.ico` (the exe, Settings and tray
  icon, embedded by `build.rs` as resource 32512). Copy it there after any change.
- Source of the geometry: generated from parameters (frame 196 square, notch 72 x 50, dot r 8-11).
