import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useMarginConfig } from "./theme";
import {
  computeProgressPercent,
  formatMediaSubtitle,
  formatMediaTime,
  formatMediaTitle,
  interpolatePositionMs,
  nextProgressTickDelayMs,
} from "./modules/media";
import { useMediaSession } from "./modules/useMediaSession";
import {
  DEFAULT_POMODORO_PAYLOAD,
  PomodoroAction,
  PomodoroPayload,
  formatPomodoroPhase,
  formatPomodoroRound,
  formatPomodoroTime,
} from "./modules/pomodoro";
import {
  INITIAL_NOTES_PAYLOAD,
  NotesPayload,
  formatNotesOpenCount,
  isNotesAtLimit,
  normalizeDraftForSubmit,
  shouldCancelNoteFocusKeyDown,
  shouldSubmitNoteKeyDown,
} from "./modules/notes";

type WidgetKind = "now_playing" | "pomodoro" | "notes";

function parseWidgetKind(raw: string | null): WidgetKind {
  switch (raw) {
    case "pomodoro":
      return "pomodoro";
    case "notes":
      return "notes";
    case "now_playing":
    default:
      return "now_playing";
  }
}

function getWidgetParams(): {
  windowLabel: string;
  widgetKind: WidgetKind;
} {
  const params = new URLSearchParams(window.location.search);
  const widgetKind = parseWidgetKind(params.get("widget"));
  const windowLabel = params.get("label") || `widgets-${widgetKind}`;
  return { windowLabel, widgetKind };
}

function usePomodoro(): {
  pomodoro: PomodoroPayload;
  sendAction: (action: PomodoroAction) => void;
} {
  const [pomodoro, setPomodoro] = useState<PomodoroPayload>(DEFAULT_POMODORO_PAYLOAD);

  useEffect(() => {
    let disposed = false;
    let receivedEvent = false;
    let unlisten: (() => void) | undefined;

    void listen<PomodoroPayload>("pomodoro-updated", (event) => {
      if (!disposed) {
        receivedEvent = true;
        setPomodoro(event.payload);
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    void invoke<PomodoroPayload>("get_pomodoro_state")
      .then((payload) => {
        if (!disposed && !receivedEvent) {
          setPomodoro(payload);
        }
      })
      .catch((err) => {
        console.error("get_pomodoro_state failed:", err);
      });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
    };
  }, []);

  const sendAction = useCallback((action: PomodoroAction) => {
    void invoke("pomodoro_action", { action }).catch((err) => {
      console.error("pomodoro_action failed:", err);
    });
  }, []);

  return { pomodoro, sendAction };
}

function useDocumentVisible(): boolean {
  const [visible, setVisible] = useState(() => !document.hidden);

  useEffect(() => {
    const onVisibilityChange = () => {
      setVisible(!document.hidden);
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => document.removeEventListener("visibilitychange", onVisibilityChange);
  }, []);

  return visible;
}

function isEventInsideButton(e: React.MouseEvent<HTMLElement>): boolean {
  const target = e.target as Element | null;
  if (target?.closest("button")) {
    return true;
  }
  const buttons = e.currentTarget.querySelectorAll("button");
  for (const btn of buttons) {
    const r = btn.getBoundingClientRect();
    if (e.clientX >= r.left && e.clientX <= r.right && e.clientY >= r.top && e.clientY <= r.bottom) {
      return true;
    }
  }
  return false;
}

function useWidgetWindow({
  windowLabel,
  widgetId,
  cardRef,
  visible,
}: {
  windowLabel: string;
  widgetId: WidgetKind;
  cardRef: React.RefObject<HTMLElement | null>;
  visible: boolean;
}) {
  const { config, revision } = useMarginConfig(windowLabel);
  const locked = config?.widgets.locked ?? false;
  const lastLayoutKeyRef = useRef<string>("");

  const reportLayout = useCallback(() => {
    if (!visible) {
      const key = "hidden";
      if (lastLayoutKeyRef.current === key) {
        return;
      }
      lastLayoutKeyRef.current = key;
      void invoke("set_widget_layout", {
        widget: widgetId,
        width: 320,
        height: 180,
        radius: 20,
        visible: false,
      }).catch((err) => {
        console.error("set_widget_layout failed:", err);
      });
      return;
    }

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
      widget: widgetId,
      width,
      height,
      radius: 20,
      visible: true,
    }).catch((err) => {
      console.error("set_widget_layout failed:", err);
    });
  }, [cardRef, visible, widgetId]);

  useLayoutEffect(() => {
    reportLayout();
  }, [reportLayout, revision]);

  useEffect(() => {
    if (!visible) {
      return;
    }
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
  }, [cardRef, reportLayout, visible]);

  const preventFocusSteal = useCallback((e: React.MouseEvent) => {
    e.preventDefault();
  }, []);

  const handleCardMouseDown = useCallback(
    (e: React.MouseEvent<HTMLElement>) => {
      e.preventDefault();
      if (locked || e.button !== 0 || isEventInsideButton(e)) {
        return;
      }
      const rect = e.currentTarget.getBoundingClientRect();
      void invoke("start_widget_drag", {
        widget: widgetId,
        offsetX: e.clientX - rect.left,
        offsetY: e.clientY - rect.top,
      }).catch((err) => {
        console.error("start_widget_drag failed:", err);
      });
    },
    [locked, widgetId],
  );

  return { locked, preventFocusSteal, handleCardMouseDown };
}

function NowPlayingWidgetView({ windowLabel }: { windowLabel: string }) {
  const {
    effectiveState,
    media,
    safeCoverArt,
    sendControl,
    markArtBroken,
  } = useMediaSession();

  const [displayPositionMs, setDisplayPositionMs] = useState(0);
  const cardRef = useRef<HTMLElement | null>(null);
  const documentVisible = useDocumentVisible();

  const showMedia = media.status !== "idle";
  const syncedAtMs = effectiveState.positionSyncedAtMs;

  const { locked, preventFocusSteal, handleCardMouseDown } = useWidgetWindow({
    windowLabel,
    widgetId: "now_playing",
    cardRef,
    visible: showMedia,
  });

  // Update progress on whole-second boundaries only while visible and playing (no 60fps loop).
  useEffect(() => {
    if (!showMedia) {
      setDisplayPositionMs(0);
      return;
    }

    if (!documentVisible) {
      return;
    }

    const computeNow = () =>
      interpolatePositionMs(
        media.position_ms,
        media.duration_ms,
        performance.now() - syncedAtMs,
        media.status,
        media.playback_rate,
      );

    const initial = computeNow();
    setDisplayPositionMs(initial);

    if (media.status !== "playing") {
      return;
    }

    let timeoutId: number | undefined;
    const scheduleNext = (currentPos: number) => {
      const delay = nextProgressTickDelayMs(
        currentPos,
        media.duration_ms,
        media.playback_rate,
      );
      if (delay === null) {
        return;
      }
      timeoutId = window.setTimeout(() => {
        const nextPos = computeNow();
        setDisplayPositionMs(nextPos);
        scheduleNext(nextPos);
      }, delay);
    };

    scheduleNext(initial);
    return () => {
      if (timeoutId !== undefined) {
        window.clearTimeout(timeoutId);
      }
    };
  }, [showMedia, media, syncedAtMs, documentVisible]);

  const displayTitle = formatMediaTitle(media);
  const subtitle = showMedia ? formatMediaSubtitle(media.artist, media.app_name) : "";
  const isPlaying = media.status === "playing";
  const progressPct = showMedia
    ? computeProgressPercent(displayPositionMs, media.duration_ms)
    : 0;
  const elapsedText = showMedia ? formatMediaTime(displayPositionMs) : "--:--";
  const totalText =
    showMedia && media.duration_ms > 0 ? formatMediaTime(media.duration_ms) : "--:--";

  return (
    <main className="widgets-stage" onMouseDown={preventFocusSteal}>
      {showMedia && (
        <section
          className="widget-card widget-media"
          ref={cardRef}
          data-draggable={!locked ? "true" : undefined}
          aria-label={`${displayTitle}${subtitle ? ` — ${subtitle}` : ""}`}
          onMouseDown={handleCardMouseDown}
        >
          <div className="widget-media-head">
            <span className="widget-media-art" aria-hidden="true">
              {safeCoverArt && (
                <img
                  className="widget-media-art-img"
                  src={safeCoverArt}
                  alt=""
                  draggable={false}
                  onError={() => markArtBroken(safeCoverArt)}
                />
              )}
            </span>
            <div className="widget-media-meta">
              <strong className="widget-media-title" title={displayTitle}>
                {displayTitle}
              </strong>
              {subtitle && (
                <small className="widget-media-sub" title={subtitle}>
                  {subtitle}
                </small>
              )}
            </div>
          </div>

          <div className="widget-media-bar">
            <span>{elapsedText}</span>
            <div className="widget-media-track" aria-hidden="true">
              <span style={{ width: `${progressPct}%` }} />
            </div>
            <span>{totalText}</span>
          </div>

          <div className="widget-media-ctl">
            <button
              type="button"
              aria-label="Previous"
              disabled={!media.controls.can_previous}
              onMouseDown={preventFocusSteal}
              onClick={() => sendControl("previous")}
            >
              <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                <path d="M2 3h2v10H2zM14 3v10L5 8z" />
              </svg>
            </button>

            <button
              type="button"
              aria-label={isPlaying ? "Pause" : "Play"}
              disabled={!media.controls.can_play_pause}
              onMouseDown={preventFocusSteal}
              onClick={() => sendControl("play_pause")}
            >
              {isPlaying ? (
                <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                  <path d="M4 3h3v10H4zM9 3h3v10H9z" />
                </svg>
              ) : (
                <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                  <path d="M4 3v10l9-5z" />
                </svg>
              )}
            </button>

            <button
              type="button"
              aria-label="Next"
              disabled={!media.controls.can_next}
              onMouseDown={preventFocusSteal}
              onClick={() => sendControl("next")}
            >
              <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                <path d="M12 3h2v10h-2zM2 3v10l9-5z" />
              </svg>
            </button>
          </div>
        </section>
      )}
    </main>
  );
}

function PomodoroWidgetView({ windowLabel }: { windowLabel: string }) {
  const { pomodoro, sendAction } = usePomodoro();
  const cardRef = useRef<HTMLElement | null>(null);
  const { locked, preventFocusSteal, handleCardMouseDown } = useWidgetWindow({
    windowLabel,
    widgetId: "pomodoro",
    cardRef,
    visible: true,
  });

  const phaseLabel = formatPomodoroPhase(pomodoro.phase);
  const roundLabel = formatPomodoroRound(pomodoro.round, pomodoro.total_rounds);
  const timeText = formatPomodoroTime(pomodoro.remaining_ms);
  const isRunning = pomodoro.status === "running";

  return (
    <main className="widgets-stage" onMouseDown={preventFocusSteal}>
      <section
        className="widget-card widget-pomodoro"
        ref={cardRef}
        data-draggable={!locked ? "true" : undefined}
        aria-label={`${phaseLabel}, ${roundLabel}, ${timeText}`}
        onMouseDown={handleCardMouseDown}
      >
        <div className="widget-pomodoro-head">
          <span className="widget-label">{phaseLabel}</span>
          <span className="widget-pomodoro-round">{roundLabel}</span>
        </div>

        <div className="widget-pomodoro-time">{timeText}</div>

        <div className="widget-pomodoro-ctl">
          <button
            type="button"
            aria-label={isRunning ? "Pause" : "Start"}
            onMouseDown={preventFocusSteal}
            onClick={() => sendAction("toggle")}
          >
            {isRunning ? (
              <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
                <path d="M4 3h3v10H4zM9 3h3v10H9z" />
              </svg>
            ) : (
              <svg
                className="widget-pomodoro-play"
                width="16"
                height="16"
                viewBox="0 0 16 16"
                fill="currentColor"
                aria-hidden="true"
              >
                <path d="M4 3v10l9-5z" />
              </svg>
            )}
          </button>

          <button
            type="button"
            aria-label="Reset"
            onMouseDown={preventFocusSteal}
            onClick={() => sendAction("reset")}
          >
            <svg
              width="16"
              height="16"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.6"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="M3.5 8a4.5 4.5 0 1 0 1.2-3.05" />
              <path d="M3.5 3v2.5H6" />
            </svg>
          </button>

          <button
            type="button"
            aria-label="Skip"
            onMouseDown={preventFocusSteal}
            onClick={() => sendAction("skip")}
          >
            <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
              <path d="M12 3h2v10h-2zM2 3v10l9-5z" />
            </svg>
          </button>
        </div>
      </section>
    </main>
  );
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

  const { locked, preventFocusSteal } = useWidgetWindow({
    windowLabel,
    widgetId: "notes",
    cardRef,
    visible: true,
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

function WidgetsView({
  windowLabel,
  widgetKind,
}: {
  windowLabel: string;
  widgetKind: WidgetKind;
}) {
  switch (widgetKind) {
    case "pomodoro":
      return <PomodoroWidgetView windowLabel={windowLabel} />;
    case "notes":
      return <NotesWidgetView windowLabel={windowLabel} />;
    case "now_playing":
    default:
      return <NowPlayingWidgetView windowLabel={windowLabel} />;
  }
}

export default function App() {
  const { windowLabel, widgetKind } = getWidgetParams();
  return <WidgetsView windowLabel={windowLabel} widgetKind={widgetKind} />;
}
