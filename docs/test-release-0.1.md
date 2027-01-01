# Testing release 0.1 on real devices

Untested so far: anything below. The automatic tests cover the rest, on one machine without internet.
Tried on an Android emulator only: installing over an older version, the keyboard, the back button, refusing the
camera, scanning the code of the `orgzr` command on the Mac through a simulated camera, and syncing both ways with it.
0.1.2, between two emulators and with the `orgzr` command: pairing exchanges nothing, receiving by hand, a deletion
named, Automatique, the setting after a restart, coming back from the home screen.

Ids refer to `docs/specs/release-0.1.md`, `docs/specs/desktop-and-camera.md` (OT-9, OT-10) and
`docs/specs/receive-sync.md` (OT-11 to OT-13).

## Install

1. Build: `./scripts/release.sh`. The files are in `dist/`.
2. Mac: open the `.dmg`, drag orgzr to Applications, open it.
   macOS may ask for access to the local network. Accept: without it, sync goes through a relay and is slower.
   If a firewall filters outgoing connections by program (LuLu, Little Snitch), allow orgzr: otherwise the other devices
   cannot be reached.
3. Phone: allow USB debugging, plug it in, then `adb install -r dist/orgzr-0.1.2.apk`.
   Without a cable: copy the `.apk` to the phone and open it; Android asks to allow the installation.

The Mac app opens the same list as the `orgzr` command.

0.1.2 does not talk to 0.1.1: install it on both. The list and the paired devices are kept.

## Pair and sync (OT-1, OT-2)

1. Mac: Appareils, Ajouter un appareil. A QR code appears, valid for 5 minutes.
2. Phone: Appareils, Rejoindre un appareil, allow the camera, scan.
   Expected: each device names the other. Nothing is exchanged yet.
3. Add an item on the Mac, then press the dot on the phone.
   Expected: the item is on the phone, which says `<Mac> : ajouté …`. Nothing changed on the Mac.
4. Turn Wi-Fi off on the phone, wait for mobile data, add an item on the Mac, press the dot on the phone.
   Expected: same result. This is the point that decides whether 0.1 is done.

## Receive (OT-12)

1. Delete an item on the Mac. Expected: the dot of the phone goes hollow, its list does not change.
2. Press the dot on the phone. Expected: the item goes, and its name is shown.
3. Phone: Appareils, Réglages, Automatique. Delete another item on the Mac.
   Expected: it goes from the phone within a few seconds, without a press, and its name is shown.
4. Close the app on the phone, open it again. Expected: still Automatique.
5. Close the Mac, then press the dot on the phone.
   Expected: the Mac cannot be reached, with the time of the last reception.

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
| Mac: Cmd+N, Cmd+S, Cmd+1, Cmd+2, Cmd+, and Escape | add, receive, Courses, Appareils, Réglages, back | OT-9 |
| Mac: the icons, then Réglages, Libellés de la barre, Affichés | the name on hover, then next to each icon | OT-11 |
| The lines that say what changed | clear and short | OT-13 |

Pairing two computers: on the first, Ajouter un appareil then Copier le lien; send it by a private channel;
on the second, Rejoindre un appareil and paste it.
