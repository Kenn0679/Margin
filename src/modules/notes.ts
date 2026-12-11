export const MAX_NOTES_ITEMS = 200;
export const MAX_NOTE_TEXT_CHARS = 500;
export const NOTES_VISIBLE_ROWS = 6;
export const NOTES_ROW_HEIGHT_PX = 28;

export interface NoteItem {
  id: string;
  text: string;
  done: boolean;
}

export interface NotesPayload {
  available: boolean;
  items: NoteItem[];
  open_count: number;
  max_items: number;
  max_text_chars: number;
}

export const INITIAL_NOTES_PAYLOAD: NotesPayload = {
  available: true,
  items: [],
  open_count: 0,
  max_items: MAX_NOTES_ITEMS,
  max_text_chars: MAX_NOTE_TEXT_CHARS,
};

export interface NoteKeyEventLike {
  key: string;
  isComposing?: boolean;
  keyCode?: number;
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  shiftKey?: boolean;
}

export function countOpenNotes(items: readonly NoteItem[]): number {
  let count = 0;
  for (const item of items) {
    if (!item.done) {
      count += 1;
    }
  }
  return count;
}

export function formatNotesOpenCount(payload: NotesPayload): string {
  if (!payload.available) {
    return "—";
  }
  return String(
    Number.isFinite(payload.open_count) && payload.open_count >= 0
      ? Math.floor(payload.open_count)
      : countOpenNotes(payload.items),
  );
}

/**
 * Strips control characters, trims whitespace, and caps length by Unicode code points
 * (matching Rust's `sanitize_note_text`).
 */
export function normalizeDraftForSubmit(
  raw: string,
  maxChars: number = MAX_NOTE_TEXT_CHARS,
): string {
  const limit = Number.isFinite(maxChars) && maxChars > 0 ? Math.floor(maxChars) : MAX_NOTE_TEXT_CHARS;
  const out: string[] = [];

  for (const ch of raw) {
    const code = ch.codePointAt(0) ?? 0;
    let mapped = ch;
    if (
      ch === "\r" ||
      ch === "\n" ||
      ch === "\t" ||
      ch === "\u2028" ||
      ch === "\u2029"
    ) {
      mapped = " ";
    } else if ((code >= 0x00 && code <= 0x1f) || (code >= 0x7f && code <= 0x9f)) {
      continue;
    }

    if (out.length === 0 && /\s/.test(mapped)) {
      continue;
    }

    if (out.length >= limit) {
      break;
    }

    out.push(mapped);
  }

  while (out.length > 0 && /\s/.test(out[out.length - 1])) {
    out.pop();
  }

  return out.join("");
}

export function isNotesAtLimit(payload: NotesPayload): boolean {
  return payload.available && payload.items.length >= payload.max_items;
}

/**
 * Returns true only for a plain Enter keydown outside IME composition (protects Vietnamese
 * IME / UniKey and CJK IME composition Enter from submitting half-composed text).
 */
export function shouldSubmitNoteKeyDown(
  event: NoteKeyEventLike,
  composingRef: boolean,
): boolean {
  if (event.key !== "Enter") {
    return false;
  }
  if (composingRef || event.isComposing || event.keyCode === 229) {
    return false;
  }
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) {
    return false;
  }
  return true;
}

/**
 * Returns true for Escape outside IME composition so Escape cancels composition first
 * rather than prematurely giving away keyboard focus.
 */
export function shouldCancelNoteFocusKeyDown(
  event: NoteKeyEventLike,
  composingRef: boolean,
): boolean {
  if (event.key !== "Escape") {
    return false;
  }
  if (composingRef || event.isComposing || event.keyCode === 229) {
    return false;
  }
  return true;
}
