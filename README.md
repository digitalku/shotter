<p align="center">
  <img src="data/icons/hicolor/scalable/apps/com.digitalku.shotter.svg" width="96" alt="Shotter">
</p>

<h1 align="center">Shotter</h1>

<p align="center">Screenshots and screen recordings for GNOME on Wayland: capture, annotate, record, and trim.</p>

Take a screenshot and it is copied, saved, and opened in an editor where you can crop it, draw arrows and boxes, add
text, or pixelate what should stay private. Record the screen, a window, or just an area, with system audio, the
microphone, or both, then cut the start and end off in the trimmer.

Shotter is a Linux rewrite of [DyskShot](https://github.com/DyskLab/dyskshot), a macOS app by Fanny (DyskLab). It
is written in Rust with GTK 4 and libadwaita, and captures through the desktop's own portals, so it works under
Wayland without extra permissions.

> **Early days.** Version 0.1, developed on Ubuntu 26.04 with GNOME 50. Other Wayland desktops with
> xdg-desktop-portal should work, but haven't been tried.

## Features

- **Screenshots:** GNOME's own screenshot tool (area, window, or screen), Full Screen, which takes the whole monitor
  the pointer is on in one click, or Quick Area, which freezes every monitor and lets you drag a rectangle on one. Each capture is copied to the clipboard and saved to
  `~/Pictures/Screenshots`.
- **Editor:** crop, arrow, rectangle, text, pen, highlighter, and pixelate, in seven colours and twelve sizes. The
  tool, colour, and size you used last are there again next time. Select and move what you drew, undo and redo, and
  view at 100% for a pixel-exact look. Closing the editor saves the capture with its annotations, and **Copy** copies
  it and closes. **Save As** writes a separate file. A picture opened from a file isn't saved over without asking.
- **History:** every screenshot of the last seven days, in a window of its own (the clock button in the panel, or
  History in the top-bar menu). Click one, or its edit button, to open it in the editor again, with its annotations
  still there as annotations: move them, restyle them, delete them, or add more, and save again. The buttons under
  each one also copy it, upload it, or remove it from History. History keeps the capture as it was
  taken, so nothing drawn is ever burned in for good. Older screenshots leave History by themselves; the saved files
  in `~/Pictures/Screenshots` stay.
- **Screen recording:** a monitor or window through GNOME's sharing dialog, or a selected area of the screen. Audio
  can be off, system audio, the microphone, or both mixed together. Recordings are H.264 and AAC in MP4, saved to
  `~/Videos/Screencasts`.
- **Trimmer:** opens when a recording stops. Drag two handles to choose the part to keep, preview it, and save it as a
  new file, or copy it to paste into Files or a chat. The cut is exact to the frame.
- **Top-bar icon:** every capture and recording is one click away in the top bar. While recording, the icon turns
  into a red dot with the time next to it: double-click it to stop, or click it and choose Stop Recording. With the
  icon there, closing the window keeps Shotter running; **Quit** in the menu ends it. GNOME shows the icon through an
  AppIndicator extension, which Ubuntu turns on by default; without one, Shotter works from its window.
- **Upload:** the share button in the trimmer and the editor uploads the video or picture to
  [Catbox](https://catbox.moe) and copies the link, ready to paste into a chat. In the trimmer it uploads the kept
  part, saved first like Save does. Catbox takes files up to 200 MB and keeps them until they go two years without a
  view. Bigger files, up to 1 GB, can go to Litterbox instead, which deletes them after three days. Anyone with a link
  can open the file, and anonymous uploads cannot be deleted, so keep private material off them.

## Get it

Install the Flatpak from the [Digitalku remote](https://flatpak.digitalku.com), which also brings updates through
GNOME Software:

```bash
flatpak install https://flatpak.digitalku.com/com.digitalku.shotter.flatpakref
```

Or build it from source.

### Build from source

On Ubuntu 26.04:

```bash
sudo apt install cargo rustc libgtk-4-dev libadwaita-1-dev \
  gstreamer1.0-tools gstreamer1.0-pipewire gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-ugly gstreamer1.0-libav ffmpeg wl-clipboard
git clone git@github.com:digitalku/shotter.git
cd shotter
cargo run
```

The GStreamer packages, `ffmpeg`, and `wl-clipboard` are needed at run time: recording runs a GStreamer pipeline,
`ffmpeg` writes the MP4 and the trimmed copy, and `wl-copy` puts screenshots on the clipboard.

`shotter picture.png` opens a picture in the editor, and `shotter video.mp4` opens a video in the trimmer.

To add Shotter to Activities for your user, with its icon and a desktop entry, run `scripts/install-local.sh`.
`scripts/install-local.sh uninstall` removes it again.

## Keys

**Global shortcuts** are off until you turn them on in the panel's menu, under **Keyboard Shortcuts**. GNOME then asks
you to confirm the keys, or choose others; **Change…** in the same place opens that again.

| Action | Suggested key |
|---|---|
| Full Screen (the monitor under the pointer) | Ctrl+Shift+3 |
| Quick Area | Ctrl+Shift+4 |
| GNOME's screenshot tool | Ctrl+Shift+5 |
| Record a monitor or window, or stop | Ctrl+Shift+6 |
| Record an area, or stop | Ctrl+Shift+7 |

**Quick Area:** drag to select, hold **Shift** for a square, click or press **Enter** for the whole screen, and press
**Esc** or right-click to cancel.

**Editor:**

| Tool | Key | | Action | Key |
|---|---|---|---|---|
| Select | V | | Undo | Ctrl+Z |
| Crop | C | | Redo | Ctrl+Shift+Z |
| Arrow | A | | Copy and close | Ctrl+C |
| Rectangle | R | | Save | Ctrl+S |
| Text | T | | Save As | Ctrl+Shift+S |
| Pen | P | | View at 100% | Ctrl+1 |
| Highlighter | H | | | |
| Pixelate | B | | Upload | Ctrl+U |

**[** and **]** make strokes and text smaller and bigger, **Delete** removes the selected drawing, and **Esc**
cancels what you are drawing.

**Trimmer:** **Space** plays the kept part, **I** and **O** set its start and end at the playhead, **←** and **→** step
one second (with **Shift**, a tenth), and **Home** and **End** jump to the start and end. **Ctrl+S** saves,
**Ctrl+C** copies, and **Ctrl+U** uploads.

## Known limits

- **No border around a recorded area.** GNOME gives apps no way to draw on top of other windows, so the area isn't
  outlined while it records. GNOME's top-bar indicator and Shotter's own icon show that recording is on, and stop it.
- **Area recording asks for a monitor once per monitor.** The portal records whole monitors, and Shotter crops the
  selected area out of one. GNOME's sharing dialog appears the first time an area is recorded on a monitor: pick the
  monitor the area is on, and the choice is remembered for that monitor after that.
- **An area stays on one monitor.** With several monitors, Quick Area shows the frozen screen on each of them, and a
  selection ends at the edge of the monitor where the drag began.
- **Global shortcuts work while Shotter runs.** GNOME holds them for Shotter, which has to be running (with its
  top-bar icon, closing the window keeps it so) to hear them.

## Development

```
src/
  main.rs       main window, actions, capture and recording flow
  capture.rs    portal screenshots, cropping, saving
  area.rs       frozen-screen area selection
  clipboard.rs  copying images (wl-copy, with GTK as a fallback)
  editor/       annotation editor: document and undo history, rendering, window
  history.rs    History: the last seven days of screenshots, kept editable
  record.rs     screencast portal, GStreamer pipeline, audio, MP4 output
  trim.rs       trimmer window and ffmpeg export
  upload.rs     uploading to Catbox or Litterbox
  tray.rs       the top-bar icon and its menu
  shortcuts.rs  global shortcuts (GlobalShortcuts portal) and their dialog
  settings.rs   preferences in ~/.config/shotter/settings.ini
data/           icons, the desktop entry, and the screenshots GNOME Software shows
packaging/      the Flatpak: manifest, metainfo, build scripts
Sources/        the original macOS app (Swift), kept for reference
```

- **Tests:** `cargo test`.
- **Test hooks:** `SHOTTER_TEST_AREA="x,y,w,h"` completes an area selection by itself, `SHOTTER_TEST_EDITOR=snapshot,save`
  draws sample annotations and renders the editor to a PNG, `SHOTTER_TEST_TRIM="start,end,snapshot,save"` (or `copy`
  in place of `save`) sets a trim range, and `SHOTTER_TEST_HISTORY=snapshot,open` shows History and opens its newest
  screenshot (`reopen` opens and closes it twice), and `SHOTTER_TEST_SHORTCUTS=snapshot` renders the Keyboard Shortcuts
  dialog. Each one prints what it did to the terminal.
- **Headless:** `scripts/headless.sh SHOTTER_TEST_HISTORY=snapshot` runs Shotter in a headless GNOME Shell with its
  own folders, so the test hooks never touch your desktop. `MONITORS="1280x800 1024x768"` gives it two monitors, and
  `ACTION=capture-area` starts a capture as the panel's button does. Its header explains the rest.
- **App ID:** `com.digitalku.shotter`.
- **Flatpak:** `packaging/flatpak/build-local.sh` builds the working tree and installs it from the local remote
  `shotter-local`. `packaging/flatpak/build-release.sh` builds a tagged release for the Digitalku remote, whose
  repository (`digitalku-flatpak`) has the rest of the release steps. Both need `org.flatpak.Builder`, `org.gnome.Sdk//51`
  and `org.freedesktop.Sdk.Extension.rust-stable//26.08` from Flathub.

## License

MIT, as the original. See [LICENSE](LICENSE).
