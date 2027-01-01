# Spec: desktop-and-camera

Status: direction approved (user, 2027-01-01: sidebar, scanner without Google); details decided by the architect
during the night, to validate (D-10 to D-17)

Follows `docs/specs/release-0.1.md`. Ids continue its numbering, so that a number means one criterion in the code.

Amended by `receive-sync.md` (0.1.2): the sidebar has icons, and a Réglages screen joins it.

## Goal

1. On a computer, orgzr looks like a computer app: a sidebar and a wide window, not a phone screen.
2. On Android, scanning a pairing code works on any phone, without any Google service, and no camera failure
   closes the app.

## Non-goals

- NG-10: No change to what the phone shows, except the camera screen (IF-9).
- NG-11: No webcam scanning on a computer: it pastes the link (D-8).
- NG-12: No new module in the sidebar: Courses is the only one for now. No themes, no window size memory.
- NG-13: No change to pairing, sync, the database or the CLI.

## Context

- Crash cause, proven on 2027-01-01 by the log of a Pixel 6 and reproduced on an emulator with and without Google
  services: the release build is minified by R8, which removed the constructors of ML Kit's registrars.
  `tauri-plugin-barcode-scanner` then builds a scanner from null. It is not specific to GrapheneOS. A keep rule
  would stop the crash, but this plugin downloads its reader through Google Play services.
- `crates/orgzr-app/tauri.conf.json`: one window, 420 x 760. `crates/orgzr-app/ui/style.css`: one column at any
  width.
- `crates/orgzr-app/ui/app.js` draws the state of `ui/logic.js`. Camera code: `scan`, `readCode`, `setScanning`.
- The Android web view asks for the camera permission itself when the page calls `getUserMedia`, as long as the
  manifest declares `android.permission.CAMERA` (wry, `RustWebChromeClient.onPermissionRequest`).
- On Android, Tauri sends command arguments as JSON text: an image goes through as base64.

## Data and interfaces

### IF-8: Reading a code (Rust)

```rust
/// The text of the QR code in a grey image, one byte per pixel, row after row. None when there is no readable code,
/// or when `luma` is not a whole number of rows of `width` pixels. Never panics.
pub fn read_code(width: u32, luma: &[u8]) -> Option<String>; // orgzr_app_lib::read_code
```

Command `read_code({ width, luma })`, `luma` in standard base64 with padding: the text, or null. Text that is not
base64 gives null. Reader: the `rxing` crate, QR codes only.

### IF-9: Scanning (page)

`ui/camera.js`, an ES module without DOM:

```js
/** The text of the first code read, or null once `wanted()` is false. */
export async function scan({ open, read, pause, wanted });
// open(): Promise<{ frame(), close() }>   the camera; frame() gives { width, luma } or null when not ready yet
// read({ width, luma }): Promise<string|null>
// pause(): Promise<void>                  awaited between two images
// wanted(): boolean                       false once the user has left
/** Whether `error`, thrown by open(), means that the user or the system refused the camera. */
export function refused(error); // true for the DOMException names NotAllowedError and SecurityError
```

- The camera is closed exactly once when `open()` succeeded: a code was read, the user left, or anything failed.
- One image is read at a time. A failure of `frame` or `read` rejects with that error.
- The result of a read that ends after the user left is dropped (null).

`ui/viewfinder.js` is the real camera: `openCamera(video, wanted)` is the `open` above. `frame()` throws once the
video track has ended (`readyState` is `"ended"`): the system or another app took the camera. `close()` also takes
the image off the screen.

The screen: on Android, Rejoindre un appareil opens the back camera at once. The image is a square in the page, and
the part read is the part shown. The camera stops when the app goes to the
background and opens again when it comes back. It does not open while a pairing runs. `Coller un lien` replaces it with
the field. A refused camera shows `join.camera_denied`, any other failure `join.camera_failed`; both leave the field to
paste.

### IF-10: Layout on a computer

Window: 960 x 680 when opened, 720 x 480 at least.

At 700 px wide and 480 px high or more (`@media (min-width: 700px) and (min-height: 480px)`), the page has two
columns. Below either, the phone layout is unchanged.

- Sidebar, 200 px, same background, separated by space only. At the top, `Courses`. At the bottom, `Appareils`, then
  the sync button: the dot followed by its state in words (the text that is its accessible name). The current
  section is in `--text`, the other in `--muted`; `aria-current="page"` marks it. Ajouter and Rejoindre un
  appareil belong to Appareils.
- Content, 640 px wide at most. Its header keeps the title; its own navigation and dot are hidden.
- Courses: the add field is under the title, above the list; with a mouse or trackpad it has the focus when the screen
  opens (on a tablet that would open the keyboard).
- The actions of a screen follow its content, on the same left edge; the confirmation is 480 px wide at most.
- `×` of an item shows when the pointer is on the line or the focus is in it, only with a mouse or trackpad
  (`@media (hover: hover)`).

### IF-11: Keyboard shortcuts

`shortcut(event)` in `ui/logic.js`, `event` having `key`, `metaKey`, `ctrlKey`, `altKey`, `shiftKey`, answers:

| Keys | Answer | Effect |
|---|---|---|
| Cmd or Ctrl + N | `"add"` | opens Courses and puts the focus in the add field |
| Cmd or Ctrl + S | `"sync"` | same as the sync button |
| Cmd or Ctrl + 1 | `"list"` | opens Courses |
| Cmd or Ctrl + 2 | `"devices"` | opens Appareils |
| Escape | `"back"` | parent screen; nothing on Courses; a device name being typed is dropped |

The digits count by their place on the keyboard (`code` is `Digit1`, `Digit2`): a French keyboard writes `&` and `é`
there. Anything else, or the same keys with Alt or Shift, answers null. The letter may come in upper case (Caps Lock).
While the confirmation is open, no shortcut acts: Escape closes it. The sidebar entries and the add field say
their shortcut in a tooltip (`title`), with `⌘` on a Mac and `Ctrl+` elsewhere; no tooltip on Android. An entry of the
sidebar already shown does nothing when clicked: its message stays.

Sync without any paired device (button or shortcut) opens Appareils from Courses only: elsewhere the user is already
there, and opening it again would drop a name being typed or an invite being shown.

## Acceptance criteria

Reader (`crates/orgzr-app/tests/acceptance_reader.rs`; the images are made by the test from `qrcode`, 720 x 720, dark
50 on light 190, on a 90 background)
- AC-56: given a code holding an invite-like text of 300, 600 or 900 characters drawn at 5 px per module, upright or
  turned by 13 degrees, when `read_code` runs, then it returns the exact text.
- AC-57: given a plain grey image, random noise, an empty slice, a width of 0, or a slice that is not a whole number
  of rows, then `read_code` returns None and does not panic.

Scan loop (`crates/orgzr-app/tests/acceptance_camera.test.mjs`)
- AC-58: given a camera whose first image is not ready, whose second has no code and whose third has one, when `scan`
  runs, then it returns the text, `read` was called twice, never two at a time, and the camera is closed once.
- AC-59: given a user who leaves while the camera opens, between two images, or while an image is read, then `scan`
  returns null and the camera is closed once.
- AC-60: given an `open`, a `frame` or a `read` that fails, then `scan` rejects with that error; the camera is closed
  once if it was open.
- AC-61: `refused` is true for `NotAllowedError` and `SecurityError`, false for `NotFoundError`, `NotReadableError`
  and a plain `Error`.

Shortcuts (`crates/orgzr-app/tests/acceptance_desktop.test.mjs`)
- AC-62: `shortcut` answers as the table of IF-11, for Cmd and for Ctrl, for `n` and `N`; null for a bare `n`, for
  Cmd+Shift+N, Cmd+Alt+S, Cmd+Escape and Cmd+P.
- AC-65: given no paired device and the screen devices, invite or join, when sync is pressed, then the screen stays and
  no command is invoked; from the list, devices opens as before.

Camera of the page (`crates/orgzr-app/tests/acceptance_camera.test.mjs`, with a fake `navigator.mediaDevices`,
`document` and `video`)
- AC-66: given an open camera whose video track has ended, when `frame()` is called, then it throws.
- AC-67: given an open camera, when `close()` is called, then its tracks are stopped and `video.srcObject` is null; when
  `video` already shows the stream of a later camera, that stream stays.

Build (`crates/orgzr-app/tests/acceptance_desktop.test.mjs`, reading the files)
- AC-63: the window of `tauri.conf.json` is 960 x 680, at least 720 x 480.
- AC-64: the Android manifest declares `android.permission.CAMERA` and a camera feature that is not required, and no
  `Cargo.toml` of the workspace depends on `tauri-plugin-barcode-scanner`.

## Edge cases and errors

| Case | Behaviour | AC |
|---|---|---|
| EC-13: camera refused | `join.camera_denied`, field to paste | AC-60, AC-61, OT-10 |
| EC-14: no camera, or used by another app | `join.camera_failed`, field to paste | AC-60, AC-61 |
| EC-15: another app's QR code | read, then refused by `join` (`error.invalid_invite`) | AC-31 |
| EC-16: screen left while the camera opens | camera closed as soon as it opens | AC-59 |
| EC-18: camera taken by the system or another app during a scan | `join.camera_failed`, field to paste | AC-60, AC-66 |
| EC-19: app in the background during a scan | camera stopped, opened again on return | OT-10 |
| EC-17: phone turned on its side | phone layout: less than 480 px high | OT-9 |

## Decisions

- D-10: sidebar rather than two columns (user, 2027-01-01): budgetz will fit without a new layout.
- D-11: the camera opens in the page (`getUserMedia`) and Rust reads the image. Rejected: patching the plugin (a
  fork to maintain), a keep rule (still needs Google Play services), a reader in JavaScript (a second copy of what
  Rust can test).
- D-12: `rxing` (Apache-2.0, port of ZXing). Trial on 165 simulated images: 137 read in 1 ms, against 52 in 9 ms
  for `rqrr`.
- D-13: the layout follows the size of the window, not the system: a tablet gets the sidebar, and the code has one
  rule. The smallest Mac window stays above the limit, so a Mac never shows the phone layout.
- D-14: the add field is on top on a computer: the list is often short, and a field at the bottom of a wide window
  is far from it.
- D-15: shortcuts are shown in tooltips only, to keep the screen bare.
- D-16: shortcuts take Cmd or Ctrl everywhere: one rule, and no conflict found with the default Tauri menu.
- D-17: version 0.1.1, so that the new files are not mistaken for the first ones.

## Out of scope for tests

- OT-9: the look, checked by the architect on rendered screens at 960 x 680, 720 x 480, 390 x 844 and 844 x 390.
- OT-10: the camera in the release build, on an emulator with and without Google services: opening, reading a code,
  refusing, leaving, going to the home screen and back. The real phone is checked by the user.

## Open questions

(none)
