import test from "node:test";
import assert from "node:assert/strict";
import {
  INITIAL_NOTES_PAYLOAD,
  MAX_NOTES_ITEMS,
  MAX_NOTE_TEXT_CHARS,
  NOTES_ROW_HEIGHT_PX,
  NOTES_VISIBLE_ROWS,
  countOpenNotes,
  formatNotesOpenCount,
  isNotesAtLimit,
  normalizeDraftForSubmit,
  shouldCancelNoteFocusKeyDown,
  shouldSubmitNoteKeyDown,
} from "../src/modules/notes.ts";

test("notes helpers enforce caps, open count, untrusted text, and IME-safe Enter/Escape", () => {
  assert.equal(MAX_NOTES_ITEMS, 200);
  assert.equal(MAX_NOTE_TEXT_CHARS, 500);
  assert.equal(NOTES_VISIBLE_ROWS, 6);
  assert.equal(NOTES_ROW_HEIGHT_PX, 28);

  const items = [
    { id: "1", text: "Open 1", done: false },
    { id: "2", text: "Done 1", done: true },
    { id: "3", text: "Open 2", done: false },
  ];
  assert.equal(countOpenNotes(items), 2);
  assert.equal(
    formatNotesOpenCount({ ...INITIAL_NOTES_PAYLOAD, available: true, items, open_count: 2 }),
    "2",
  );
  assert.equal(
    formatNotesOpenCount({ ...INITIAL_NOTES_PAYLOAD, available: false, items: [], open_count: 0 }),
    "—",
  );

  assert.equal(
    isNotesAtLimit({ ...INITIAL_NOTES_PAYLOAD, available: true, items, max_items: 3 }),
    true,
  );
  assert.equal(
    isNotesAtLimit({ ...INITIAL_NOTES_PAYLOAD, available: false, items, max_items: 3 }),
    false,
  );

  // Draft normalization: strips controls, preserves Vietnamese & untrusted markup as text, caps at 500 chars.
  assert.equal(normalizeDraftForSubmit("   \r\n\t\0  "), "");
  assert.equal(normalizeDraftForSubmit("  Mua cà phê sữa đá  "), "Mua cà phê sữa đá");
  assert.equal(
    normalizeDraftForSubmit("<img src=x onerror=alert(1)>"),
    "<img src=x onerror=alert(1)>",
  );
  const longText = "ệ".repeat(MAX_NOTE_TEXT_CHARS + 25);
  assert.equal(Array.from(normalizeDraftForSubmit(longText)).length, MAX_NOTE_TEXT_CHARS);

  // Enter submits only outside IME composition and without modifiers.
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter" }, false), true);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter", isComposing: true }, false), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter" }, true), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter", keyCode: 229 }, false), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter", shiftKey: true }, false), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "Enter", ctrlKey: true }, false), false);
  assert.equal(shouldSubmitNoteKeyDown({ key: "a" }, false), false);

  // Escape cancels focus only outside IME composition.
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Escape" }, false), true);
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Escape", isComposing: true }, false), false);
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Escape" }, true), false);
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Escape", keyCode: 229 }, false), false);
  assert.equal(shouldCancelNoteFocusKeyDown({ key: "Enter" }, false), false);
});
