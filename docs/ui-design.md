# QSO Studio interface guide

The desktop window and the phone share [one page](../Resources/web/index.html).
Use the control styles in [app.css](../Resources/web/app.css) and the rendering
helpers in [app.js](../Resources/web/app.js).

## Where controls belong

- Add destinations to `PAGES`. The sidebar and the phone's **More** menu share
  the same titles and icons. Give each destination its own recognizable glyph.
- Keep the Dashboard focused on operating. An active goal can link to Goals.
  During WSPR, the Contact panel links to session status and the header keeps
  **Stop WSPR** or **Stop beacon** within reach.
- Keep **Halt Tx** easy to find. **Stop** ends operation. **Halt Tx** also
  interrupts a transmission immediately. Keep that distinction in the hints.
- In Settings, use a `.set-section` with a unique `h4` heading. The section
  picker reads those headings in page order. Render only the sections available
  to this device and keep Support last.

## Labels and feedback

Use sentence case for actions, such as **Clear spot** and **Upload whole log**.
Keep names and radio terms such as **Band Scout**, **LoTW**, **CQ** and **Tx**
intact. Use **Automatic** for the operating mode and **Adaptive** for the
strategy. The saved strategy ID remains `auto`.

Use a short verb phrase for the action. Explain its effect in the hover hint
and include a shortcut when available. Give symbol buttons a descriptive
accessible name. Use `segment()` for mutually exclusive options so the
selected style and `aria-pressed` agree.

Place the reason for a disabled action close to the control. Use the station's
explanation when available and associate the text with the control using
`aria-describedby`. Keep guidance visible on touch screens. Update it when
the station changes state.

## Visual hierarchy

| Purpose | Style | Example |
| --- | --- | --- |
| Main action | `.btn.primary` | Start listening |
| Secondary action | `.btn` | Set dial |
| Persistent choice | `.btn.toggle.on` or `.seg button.on` | DX only, Hide worked today |
| Stop or interrupt | `.btn.danger-outline` | Halt Tx |
| Supporting text | `.hint` or `.caption` | Dial guidance |

Use the system font for controls, tabular digits for changing values and
monospace for decoded messages. Use the theme colours for text, selection,
warnings and danger. Pair colour with a label or icon. Keep keyboard focus
visible, including inside segmented controls.

| CSS variable | Desktop | Touch |
| --- | ---: | ---: |
| `--control` | 28 px | 44 px |
| `--compact` | 24 px | 44 px |
| `--large` | 32 px | 50 px |
| `--control-font` | 13 px | 15 px |
| `--compact-font` | 12 px | 13.5 px |
| `--title-font` | 13 px | 15 px |
| `--control-gap` | 8 px | 8 px |

These heights are minimums for buttons. Let long labels wrap and stack groups
on narrow screens. Check a [dry run](development.md#dry-run) at 320 and 390 px
wide, near the 900 px desktop breakpoint and at the default 1280 × 820 window.
Include a disabled Start, an active session, long paths and keyboard navigation.
