# Testing release 0.1 on real devices

Untested so far: anything below. The automatic tests cover the rest, on one machine without internet.
Tried on an Android emulator only: installing over an older version, the keyboard, the back button, refusing the
camera, scanning the code of the `orgzr` command on the Mac through a simulated camera, and syncing both ways with it.

Ids refer to `docs/specs/release-0.1.md` and `docs/specs/desktop-and-camera.md` (OT-9, OT-10).

## Install

1. Build: `./scripts/release.sh`. The files are in `dist/`.
2. Mac: open the `.dmg`, drag orgzr to Applications, open it.
   macOS may ask for access to the local network. Accept: without it, sync goes through a relay and is slower.
3. Phone: allow USB debugging, plug it in, then `adb install -r dist/orgzr-0.1.1.apk`.
   Without a cable: copy the `.apk` to the phone and open it; Android asks to allow the installation.

The Mac app opens the same list as the `orgzr` command.

## Pair and sync (OT-1, OT-2)

1. Mac: Appareils, Ajouter un appareil. A QR code appears, valid for 5 minutes.
2. Phone: Appareils, Rejoindre un appareil, allow the camera, scan.
   Expected: each device names the other, and a first sync starts.
3. Add an item on the phone and another on the Mac, then tap the dot on either.
   Expected: both items on both devices.
4. Turn Wi-Fi off on the phone, wait for mobile data, add an item, tap the dot.
   Expected: same result. This is the point that decides whether 0.1 is done.

## Then

| To try | Expected | Id |
|---|---|---|
| Refuse the camera | a line says where to allow it; pasting the link still works | OT-2 |
| Refuse local network access on the Mac | sync still works, slower | OT-3 |
| Back from Wi-Fi to mobile data, or after 10 minutes in the background | the next sync works without a restart | OT-4 |
| Install the `.apk` again over the first | the list and the paired devices are still there | OT-5 |
| The screens on the phone | as in `docs/design.md` | OT-6 |
| System language in French, then in English | the app follows | OT-7 |
| Tap the add field on the phone | the keyboard does not cover it | OT-8 |
| Leave the scan within a second | the camera turns off | OT-8 |
| Back button: from a screen, then from the list | to the parent screen, then out of the app; it opens again normally | OT-8 |
| Scan the real QR code at arm's length | read within a few seconds | OT-8 |
| Go to the home screen during a scan, then back | the camera turns off, then on again | OT-10 |
| Mac: the window at its smallest, then wide | the sidebar stays, nothing is cut | OT-9 |
| Mac: Cmd+N, Cmd+S, Cmd+1, Cmd+2, Escape | add, sync, Courses, Appareils, back | OT-9 |

Pairing two computers: on the first, Ajouter un appareil then Copier le lien; send it by a private channel;
on the second, Rejoindre un appareil and paste it.
