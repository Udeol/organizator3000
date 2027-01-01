# Design

Direction chosen by the user on 2026-12-31: dark, minimalist, one neon accent. It comes from the synthwave logo,
without its decoration.

## Rules

1. One accent colour, magenta, only for what is active: the text cursor, the sync dot, the one main action of a
   screen, a progress bar. Never for decoration.
2. No box, card, shadow or border: space and text weight separate things. Icons in the navigation of a computer only, one
   stroke, no fill; everything else is said in words.
3. A screen shows its content and at most three controls. The rest is one step away.
4. State is said in words when the user must act. When all is well, a dot is enough.
5. Motion only shows work in progress, and stops under `prefers-reduced-motion`.

## Colours

CSS variables in `ui/style.css`, and nowhere else. A theme redefines them (roadmap).

| Variable | Value | Use |
|---|---|---|
| `--bg` | `#121016` | background |
| `--text` | `#ece9f1` | text |
| `--muted` | `#a39dae` | secondary text, checked items, placeholders |
| `--line` | `#302b39` | track of a progress bar, underline of an unfocused field |
| `--accent` | `#ff4fcb` | accent |

Text contrast is at least 4.5:1. The QR code is dark modules on a `--text` square: some
scanners do not read light on dark.

## Type and space

- System font. 16 px for content, 13 px for headers and secondary text, 40 px for the one key figure of a
  screen. Weights 400 and 500.
- 20 px side margins. Touch targets are at least 44 px high, even when what is drawn is smaller.
- Keyboard focus stays visible: a 2 px accent outline, or a 2 px accent underline for a text field.

## Screens of 0.1

**Courses**. Header: `Courses` on the left; `Appareils` and the sync dot on the right. The list: name, quantity
in muted text; a checked item is muted and struck through. At the bottom, the add field, always there. `Vider les
articles cochés` and `Ajouter depuis le menu` are muted text lines after the list, the first one only when an
item is checked.

The dot is the sync button: it receives the changes of the other devices. Hollow: there may be something to receive.
Full: everything was received. Pulsing: running. Its accessible name says the same in words. The messages of the spec (IF-5) appear on one muted
line under the header, then what each device changed, by name.

**Appareils**. This device's name, editable in place. The paired devices, one per line, with the last
reception in muted text and `Retirer`. `Réglages` in the header. At the bottom, `Ajouter un appareil` (accent) and `Rejoindre un appareil`.

**Réglages**. Two groups of two radio buttons, applied at once: how to sync, and the labels of the sidebar.

**QR code**. The code in the centre, the time left in the header, `Copier le lien` (accent) under the code,
`Annuler` at the bottom.

## On a computer

Same rules, another layout (`docs/specs/desktop-and-camera.md`, IF-10): a phone screen in a window is not a computer
app.

- A 64 px sidebar of icons on the same background: space separates it, not a line. Courses at the top; Appareils,
  Réglages and the sync dot at the bottom. The name and the shortcut are in the tooltip; a setting shows the names, on
  200 px. The current section is in `--text`, the others muted: the accent stays on the dot and the main action.
- The content is 640 px wide at most, next to the sidebar, not centred: the list stays where the eye left it.
- The add field is above the list, and ready to type.
- Everything starts on the left edge of the content, the actions right under what they act on: nothing is centred, and
  nothing is kept at the bottom for a thumb.
- What only the mouse needs (`×`) shows on the line under the pointer.
