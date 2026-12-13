# Margin Repository Agent Rules

## Mandatory Design Governance (Ink Design System)

1. **Read Design Spec First.** Read .claude/DESIGN_FROZEN.md in full before designing, modifying, or implementing any UI surface, widget, visual token, layout rule, or user-facing feature. It is the canonical specification.
2. **Strict Ink Tokens Only.** Use the locked Ink tokens for every surface, border, typography style, and accent. Dark Glass is neutral #111114, Dark Solid is #121215, and Dark primary text is #F4F4F6. Use the specified Light tokens, 1px neutral borders, Ink Red (#EF4444 in Dark and #E11D48 in Light), Inter, and JetBrains Mono. Warm cream, sepia, amber and ad-hoc palettes are outside the approved design.
3. **Keep Spec Synchronized.** When an explicitly approved change alters UI layout, visual tokens, or user-facing behavior, update .claude/DESIGN_FROZEN.md, mark it frozen again, and refresh DESIGN.md in the same commit.
4. **Pure Native Stack.** Keep margin-core pure Rust, Win32, Direct2D, and DirectWrite. Preserve native Win32 EDIT popups for UniKey Vietnamese input. WebView2 and Node.js are outside the application stack.
