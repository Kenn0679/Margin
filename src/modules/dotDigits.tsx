// Own 3x5 dot-matrix glyphs (0-9) and 1x5 colon, matching .claude/DESIGN_FROZEN.md.
const DOT_GLYPHS: Record<string, { width: number; bits: string }> = {
  "0": { width: 3, bits: "111101101101111" },
  "1": { width: 3, bits: "010110010010111" },
  "2": { width: 3, bits: "111001111100111" },
  "3": { width: 3, bits: "111001111001111" },
  "4": { width: 3, bits: "101101111001001" },
  "5": { width: 3, bits: "111100111001111" },
  "6": { width: 3, bits: "111100111101111" },
  "7": { width: 3, bits: "111001001001001" },
  "8": { width: 3, bits: "111101111101111" },
  "9": { width: 3, bits: "111101111001111" },
  ":": { width: 1, bits: "01010" },
};

const DOT_RADIUS = 0.44;
const GRID_HEIGHT = 5;

export function isDotMatrixCompatible(text: string): boolean {
  if (text.length === 0) return false;
  for (const ch of text) {
    if (!(ch in DOT_GLYPHS)) {
      return false;
    }
  }
  return true;
}

export function DotMatrixText({ text }: { text: string }) {
  const circles: { cx: number; cy: number }[] = [];
  let cursorX = 0;

  for (const ch of text) {
    const glyph = DOT_GLYPHS[ch];
    if (!glyph) continue;
    const { width, bits } = glyph;
    for (let i = 0; i < bits.length; i++) {
      if (bits[i] === "1") {
        circles.push({
          cx: cursorX + (i % width) + 0.5,
          cy: Math.floor(i / width) + 0.5,
        });
      }
    }
    cursorX += width + 1;
  }

  const totalWidth = Math.max(1, cursorX - 1);
  const intrinsicHeight = 13;
  const intrinsicWidth = Number((totalWidth * (intrinsicHeight / GRID_HEIGHT)).toFixed(2));

  return (
    <svg
      className="clock-dots"
      aria-hidden="true"
      focusable="false"
      width={intrinsicWidth}
      height={intrinsicHeight}
      viewBox={`0 0 ${totalWidth} ${GRID_HEIGHT}`}
    >
      {circles.map((dot, idx) => (
        <circle key={idx} cx={dot.cx} cy={dot.cy} r={DOT_RADIUS} />
      ))}
    </svg>
  );
}
