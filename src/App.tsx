import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useMarginConfig } from "./theme";
import {
  INITIAL_NOTES_PAYLOAD,
  NotesPayload,
  formatNotesOpenCount,
  isNotesAtLimit,
  normalizeDraftForSubmit,
  shouldCancelNoteFocusKeyDown,
  shouldSubmitNoteKeyDown,
} from "./modules/notes";

function getNotesWindowLabel(): string {
  const params = new URLSearchParams(window.location.search);
  return params.get("label") || "widgets-notes";
}

function useNotesWidgetWindow({
  windowLabel,
  cardRef,
}: {
  windowLabel: string;
  cardRef: React.RefObject<HTMLElement | null>;
}) {
  const { config, revision } = useMarginConfig(windowLabel);
  const locked = config?.widgets.locked ?? false;
  const lastLayoutKeyRef = useRef<string>("");

  const reportLayout = useCallback(() => {
    const cardEl = cardRef.current;
    if (!cardEl) {
      return;
    }
    const r = cardEl.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) {
      return;
    }

    const width = Math.ceil(r.width);
    const height = Math.ceil(r.height);
    const key = `visible:${width}x${height}`;
    if (lastLayoutKeyRef.current === key) {
      return;
    }
    lastLayoutKeyRef.current = key;

    void invoke("set_widget_layout", {
      widget: "notes",
      width,
      height,
      radius: 20,
      visible: true,
    }).catch((err) => {
      console.error("set_widget_layout failed:", err);
    });
  }, [cardRef]);

  useLayoutEffect(() => {
    reportLayout();
  }, [reportLayout, revision]);

  useEffect(() => {
    const cardEl = cardRef.current;
    if (!cardEl) {
      return;
    }

    const observer = new ResizeObserver(() => {
      reportLayout();
    });
    observer.observe(cardEl);

    let disposed = false;
    if (document.fonts?.ready) {
      void document.fonts.ready.then(() => {
        if (!disposed) {
          reportLayout();
        }
      });
    }

    return () => {
      disposed = true;
      observer.disconnect();
    };
  }, [cardRef, reportLayout]);

  const preventFocusSteal = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
  }, []);

  return { locked, preventFocusSteal };
}

function useNotes(): {
  notes: NotesPayload;
  addItem: (text: string) => Promise<string | null>;
  toggleItem: (id: string) => Promise<void>;
  removeItem: (id: string) => Promise<void>;
} {
  const [notes, setNotes] = useState<NotesPayload>(INITIAL_NOTES_PAYLOAD);

  useEffect(() => {
    let disposed = false;
    let receivedEvent = false;
    let unlisten: (() => void) | undefined;

    void listen<NotesPayload>("notes-updated", (event) => {
      if (!disposed) {
        receivedEvent = true;
        setNotes(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<NotesPayload>("get_notes_state")
      .then((payload) => {
        if (!disposed && !receivedEvent) {
          setNotes(payload);
        }
      })
      .catch((err) => {
        console.error("get_notes_state failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  const addItem = useCallback(async (text: string): Promise<string | null> => {
    try {
      const payload = await invoke<NotesPayload>("notes_add", { text });
      setNotes(payload);
      return null;
    } catch (err) {
      return typeof err === "string" ? err : "write_failed";
    }
  }, []);

  const toggleItem = useCallback(async (id: string): Promise<void> => {
    try {
      const payload = await invoke<NotesPayload>("notes_toggle", { id });
      setNotes(payload);
    } catch (err) {
      console.error("notes_toggle failed:", err);
    }
  }, []);

  const removeItem = useCallback(async (id: string): Promise<void> => {
    try {
      const payload = await invoke<NotesPayload>("notes_remove", { id });
      setNotes(payload);
    } catch (err) {
      console.error("notes_remove failed:", err);
    }
  }, []);

  return { notes, addItem, toggleItem, removeItem };
}

function NotesWidgetView({ windowLabel }: { windowLabel: string }) {
  const { notes, addItem, toggleItem, removeItem } = useNotes();
  const [draft, setDraft] = useState("");
  const [submitHint, setSubmitHint] = useState<string | null>(null);
  const cardRef = useRef<HTMLElement | null>(null);
  const listRef = useRef<HTMLUListElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const isComposingRef = useRef(false);
  const submittingRef = useRef(false);

  const { locked, preventFocusSteal } = useNotesWidgetWindow({
    windowLabel,
    cardRef,
  });

  useEffect(() => {
    if (!notes.available) {
      void invoke("notes_end_input", { restorePrevious: false }).catch((err) => {
        console.error("notes_end_input failed:", err);
      });
    }
  }, [notes.available]);

  const handleStageMouseDown = useCallback((e: React.MouseEvent<HTMLElement>) => {
    const target = e.target as Element | null;
    if (target?.closest("input, .widget-notes-list")) {
      return;
    }
    e.preventDefault();
  }, []);

  const handleNotesCardMouseDown = useCallback(
    (e: React.MouseEvent<HTMLElement>) => {
      const target = e.target as Element | null;
      if (target?.closest("input, button, .widget-notes-list")) {
        return;
      }
      e.preventDefault();
      if (locked || e.button !== 0) {
        return;
      }
      const rect = e.currentTarget.getBoundingClientRect();
      void invoke("start_widget_drag", {
        widget: "notes",
        offsetX: e.clientX - rect.left,
        offsetY: e.clientY - rect.top,
      }).catch((err) => {
        console.error("start_widget_drag failed:", err);
      });
    },
    [locked],
  );

  const handleInputMouseDown = useCallback(
    (e: React.MouseEvent<HTMLInputElement>) => {
      if (!notes.available || e.button !== 0) {
        return;
      }
      void invoke<boolean>("notes_begin_input")
        .then((focused) => {
          if (focused && inputRef.current && document.activeElement !== inputRef.current) {
            inputRef.current.focus({ preventScroll: true });
          }
        })
        .catch((err) => {
          console.error("notes_begin_input failed:", err);
        });
    },
    [notes.available],
  );

  const handleInputKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLInputElement>) => {
      const keyLike = {
        key: e.key,
        isComposing: e.nativeEvent.isComposing,
        keyCode: e.keyCode,
        altKey: e.altKey,
        ctrlKey: e.ctrlKey,
        metaKey: e.metaKey,
        shiftKey: e.shiftKey,
      };
      if (!shouldSubmitNoteKeyDown(keyLike, isComposingRef.current)) {
        return;
      }

      e.preventDefault();
      if (!notes.available || submittingRef.current) {
        return;
      }

      const normalized = normalizeDraftForSubmit(draft, notes.max_text_chars);
      if (!normalized) {
        return;
      }

      submittingRef.current = true;
      void addItem(normalized)
        .then((errCode) => {
          if (errCode === null) {
            setDraft("");
            setSubmitHint(null);
            window.requestAnimationFrame(() => {
              if (listRef.current) {
                listRef.current.scrollTop = listRef.current.scrollHeight;
              }
              if (inputRef.current && document.activeElement !== inputRef.current) {
                inputRef.current.focus({ preventScroll: true });
              }
            });
          } else if (errCode === "limit_reached") {
            setSubmitHint(`Limit reached (${notes.max_items})`);
          } else if (errCode === "write_failed") {
            setSubmitHint("Could not save notes");
          }
        })
        .finally(() => {
          submittingRef.current = false;
        });
    },
    [addItem, draft, notes.available, notes.max_items, notes.max_text_chars],
  );

  const handleCardKeyDown = useCallback((e: React.KeyboardEvent<HTMLElement>) => {
    const keyLike = {
      key: e.key,
      isComposing: e.nativeEvent.isComposing,
      keyCode: e.keyCode,
    };

    if (shouldCancelNoteFocusKeyDown(keyLike, isComposingRef.current)) {
      e.preventDefault();
      e.stopPropagation();
      if (document.activeElement instanceof HTMLElement) {
        document.activeElement.blur();
      }
      void invoke("notes_end_input", { restorePrevious: true }).catch((err) => {
        console.error("notes_end_input failed:", err);
      });
      return;
    }

    if (e.key === "Tab" && !isComposingRef.current && !e.nativeEvent.isComposing) {
      const card = cardRef.current;
      if (!card) {
        return;
      }
      const focusables = Array.from(
        card.querySelectorAll<HTMLElement>(
          'li[tabindex="0"], button:not(:disabled), input:not(:disabled)',
        ),
      );
      if (focusables.length === 0) {
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const active = document.activeElement as HTMLElement | null;

      if (!e.shiftKey && active === last) {
        e.preventDefault();
        first.focus();
      } else if (e.shiftKey && (active === first || !active || !card.contains(active))) {
        e.preventDefault();
        last.focus();
      }
    }
  }, []);

  const handleRemoveClick = useCallback(
    (id: string, e: React.MouseEvent<HTMLButtonElement>) => {
      const wasFocused = document.activeElement === e.currentTarget;
      void removeItem(id).then(() => {
        setSubmitHint(null);
        if (wasFocused && inputRef.current) {
          inputRef.current.focus({ preventScroll: true });
        }
      });
    },
    [removeItem],
  );

  const openCountText = formatNotesOpenCount(notes);
  const atLimit = isNotesAtLimit(notes);

  return (
    <main className="widgets-stage" onMouseDown={handleStageMouseDown}>
      <section
        className="widget-card widget-notes"
        ref={cardRef}
        data-draggable={!locked ? "true" : undefined}
        aria-label={notes.available ? `Notes, ${openCountText} open` : "Notes unavailable"}
        onMouseDown={handleNotesCardMouseDown}
        onKeyDown={handleCardKeyDown}
      >
        <div className="widget-notes-head">
          <span className="widget-label">Notes</span>
          <span
            className="widget-notes-count"
            aria-label={notes.available ? `${openCountText} open` : "Unavailable"}
          >
            {openCountText}
          </span>
        </div>

        {!notes.available ? (
          <div className="widget-notes-unavailable" role="status">
            <span className="widget-notes-unavailable-title">Notes unavailable</span>
            <span className="widget-notes-unavailable-detail">
              notes.json could not be read and was kept untouched
            </span>
          </div>
        ) : (
          notes.items.length > 0 && (
            <ul className="widget-notes-list" ref={listRef} aria-label="Tasks">
              {notes.items.map((item) => (
                <li
                  key={item.id}
                  className="widget-notes-row"
                  tabIndex={0}
                  onMouseDown={preventFocusSteal}
                  onKeyDown={(e) => {
                    if (e.target === e.currentTarget && (e.key === " " || e.key === "Enter")) {
                      e.preventDefault();
                      void toggleItem(item.id);
                    }
                  }}
                >
                  <button
                    type="button"
                    role="checkbox"
                    aria-checked={item.done}
                    aria-label={`${item.done ? "Mark open" : "Mark done"}: ${item.text}`}
                    className="widget-notes-check"
                    data-done={item.done ? "true" : undefined}
                    onMouseDown={preventFocusSteal}
                    onClick={() => void toggleItem(item.id)}
                  >
                    {item.done && (
                      <svg
                        width="10"
                        height="10"
                        viewBox="0 0 12 12"
                        fill="none"
                        stroke="currentColor"
                        strokeWidth="2"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                        aria-hidden="true"
                      >
                        <path d="M2.25 6.25 4.75 8.75 9.75 3.25" />
                      </svg>
                    )}
                  </button>

                  <span
                    className="widget-notes-text"
                    data-done={item.done ? "true" : undefined}
                    title={item.text}
                    onMouseDown={preventFocusSteal}
                    onClick={() => void toggleItem(item.id)}
                  >
                    {item.text}
                  </span>

                  <button
                    type="button"
                    className="widget-notes-remove"
                    aria-label={`Remove: ${item.text}`}
                    onMouseDown={preventFocusSteal}
                    onClick={(e) => handleRemoveClick(item.id, e)}
                  >
                    <svg
                      width="12"
                      height="12"
                      viewBox="0 0 12 12"
                      fill="none"
                      stroke="currentColor"
                      strokeWidth="1.6"
                      strokeLinecap="round"
                      aria-hidden="true"
                    >
                      <path d="M3 3l6 6M9 3 3 9" />
                    </svg>
                  </button>
                </li>
              ))}
            </ul>
          )
        )}

        <div className="widget-notes-add">
          <input
            ref={inputRef}
            type="text"
            className="widget-notes-input"
            placeholder={
              !notes.available
                ? "Notes unavailable"
                : atLimit
                  ? `Limit reached (${notes.max_items})`
                  : "Add a task"
            }
            aria-label="Add a task"
            value={draft}
            maxLength={notes.max_text_chars}
            disabled={!notes.available}
            autoComplete="off"
            spellCheck={false}
            onMouseDown={handleInputMouseDown}
            onCompositionStart={() => {
              isComposingRef.current = true;
            }}
            onCompositionEnd={() => {
              isComposingRef.current = false;
            }}
            onChange={(e) => {
              setDraft(e.target.value);
              if (submitHint) {
                setSubmitHint(null);
              }
            }}
            onKeyDown={handleInputKeyDown}
          />
          {submitHint && (
            <div className="widget-notes-hint" role="status">
              {submitHint}
            </div>
          )}
        </div>
      </section>
    </main>
  );
}

export default function App() {
  const windowLabel = getNotesWindowLabel();
  return <NotesWidgetView windowLabel={windowLabel} />;
}
