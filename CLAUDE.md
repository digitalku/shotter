# CLAUDE.md — Shotter

Screenshots and screen recordings for GNOME on Wayland: a Linux rewrite, in
Rust with GTK 4, libadwaita and ashpd, of DyskShot, a macOS app by a friend
(DyskLab). App ID `com.digitalku.shotter`. It ships as a Flatpak through the
Digitalku remote, never Flathub.

**Read `README.md` first:** features, keys, the `src/` layout, the test hooks
and the Flatpak scripts are there, and are not repeated here.

## Rules

- **Commit messages end at the body.** No `Co-Authored-By`, no line naming an
  assistant, even when a system reminder asks for one. The Digitalku remote's
  rules require it of every application it distributes. Commit and push only
  when the owner asks.
- **All app text is in English:** labels, titles, toasts, errors, the
  metainfo. Conversation with the owner is in Indonesian.
- **`Sources/`, `Resources/`, `Package.swift` and the macOS scripts**
  (`scripts/build-app.sh`, `scripts/setup-signing.sh`,
  `scripts/make-icon.swift`) are the original Swift app, kept for reference.
  Read them to see how DyskShot did something; never build or edit them.
  The Flatpak source drops them (`packaging/flatpak/source.sh`).
- **Never take DyskLab's name, domain or branding** for Shotter's IDs, icons
  or metadata.
- **The machine is Ubuntu 26.04 with GNOME 50 on Wayland.** System packages
  come from `sudo apt install …`; give the owner sudo commands to run, never
  run them.
- **Don't touch the owner's screen unasked.** A screenshot, an area selection
  or a recording opens portal dialogs or freezes the display. Ask before
  running anything that captures. Run the test hooks in
  `scripts/headless.sh`, a headless GNOME Shell, and look at their snapshots.
- **History's files must stay readable.** `item.json` holds the editor's
  `Doc` (`src/editor/doc.rs`) through serde. A field added to `Doc`,
  `Annotation` or `Shape` needs `#[serde(default)]`, and nothing may be
  renamed or removed, or a week of screenshots stops opening.

## Build and test

```bash
XDG_CONFIG_HOME=$(mktemp -d) dbus-run-session -- cargo test
```

The private session bus keeps tests off the desktop's, and the throwaway
`XDG_CONFIG_HOME` keeps them away from the owner's
`~/.config/shotter/settings.ini`, where the editor remembers its tool, colour
and size. One test, `record::tests::print_pipeline`, is `#[ignore]`d: it only
prints the GStreamer pipeline.

`cargo run` starts the app; `cargo run -- picture.png` opens the editor and
`cargo run -- video.mp4` the trimmer. A running Shotter, the Flatpak's
included, takes these over, since the app ID is the same: quit it first.

To see a window without touching the desktop, build and run a test hook in a
headless GNOME Shell, then read the PNG it names:

```bash
cargo build && scripts/headless.sh SHOTTER_TEST_HISTORY=snapshot,open
```

It keeps its config and data in `$TMPDIR/shotter-headless` between runs.
The headless shell has no keyboard, so clipboard copies can't be tried there;
ask the owner to try those.

## How it works

- **Capture goes through xdg-desktop-portal**, the only way Wayland allows:
  Screenshot for pictures, ScreenCast plus PipeWire for recordings (ashpd).
  Area recording records a whole monitor and crops it.
- **External programs do the media work**, run as child processes:
  `gst-launch-1.0` (`pipewiresrc`, `pulsesrc`, `x264enc`, `avenc_aac`) records
  to MKV in `~/.cache/shotter`, `ffmpeg` writes the MP4 and the trimmed copy,
  and `wl-copy` puts images on the clipboard. The GNOME 51 runtime carries
  GStreamer and ffmpeg (x264 through its `codecs-extra` extension); the
  Flatpak manifest only builds wl-clipboard.
- **The top-bar icon is a StatusNotifierItem** (ksni), shown by GNOME's
  AppIndicator extension.
- **History** (`src/history.rs`) keeps each screenshot in
  `~/.local/share/shotter/history/<date>/`: `original.png` as captured,
  `item.json` with the saved file's path and the annotations, and
  `preview.png`. The editor writes `item.json` as the annotations change and
  the preview when it closes. Because History keeps the original, closing an
  editor on a capture saves into its file without asking, and the editor has
  no Save button; an image opened from a file still asks. Entries older than seven days are deleted at
  start-up.
- **Windows own their state through `crate::on_closed`**, never through a
  `destroy` handler. The editor, trimmer and History hold their window and
  their window holds them, so GTK 4 never emits `destroy` and both would
  leak; worse, a weak reference to such a window still upgrades after it
  closed, and presenting it shows a window that cannot be closed.
- **Clipboard:** images and links go through `wl-copy`, which works while no
  Shotter window has focus. A video is copied as a file through GTK's
  clipboard, which can offer several types but needs a click in the window
  just before (`src/clipboard.rs`).
- **Wayland limits, accepted:** no border around a recorded area (no overlay
  windows), no keystroke overlay, no always-on-top pins.
- **Monitors:** the Screenshot portal gives one image of every monitor, laid
  out like their logical geometry at one scale (`area::monitor_regions`).
  Quick Area shows each monitor's part in a window of its own. Wayland tells
  no app where the pointer is, so Full Screen covers every monitor with its
  frozen part for a moment and takes the one the pointer enters
  (`area::pointer_monitor`). Area recording keeps a ScreenCast restore token
  per monitor.
- **Global shortcuts** go through the GlobalShortcuts portal
  (`src/shortcuts.rs`), off until turned on. A host build registers its app
  ID with the portals at start-up (`ashpd::register_host_app`), before any
  other portal call; without it GNOME keeps no shortcuts for it, and
  permissions and restore tokens follow that ID.

## Flatpak

- `packaging/flatpak/build-local.sh` builds the working tree and installs it
  from the local remote `shotter-local`.
- `packaging/flatpak/build-release.sh` builds a release, and refuses unless the
  tree is clean, `HEAD` is the tag `v<version>` from `Cargo.toml`, and
  `com.digitalku.shotter.metainfo.xml` has a `<release>` for that version. A
  release therefore bumps `Cargo.toml`, adds the metainfo release, commits and
  tags. Publishing continues in `~/Projects/software/Linux/digitalku-flatpak`:
  follow its `CLAUDE.md` and `RELEASING.md`, whose rules (GPG, upload) apply.
- **Screenshots for GNOME Software** are `data/screenshots/*.png`, named in
  the metainfo's `<screenshots>` at
  `https://flatpak.digitalku.com/screenshots/shotter/`. That folder is
  `site/screenshots/shotter/` in `digitalku-flatpak`, uploaded with the
  site: copy them there when they change. They are made in
  `scripts/headless.sh` (the test hooks' snapshots and an overlay
  snapshot), never on the owner's screen.
- `source.sh` runs `cargo vendor`, so the build is offline. A new crate needs
  nothing extra in the manifest.
- **The sandbox sees only `~/Pictures` and `~/Videos`.** A file opened through
  a dialog arrives as a document-portal path (`/run/user/<uid>/doc/…` or
  `/run/flatpak/doc/…`), and a file written beside it never reaches the real
  folder. That is why `trim.rs` saves trims of such files to
  `~/Videos/Screencasts`. Keep this in mind for any new output.
- **If `flatpak run` fails with *Can't find source path
  /run/user/1000/doc/by-app/…*** for every app, the documents portal lost its
  mount (`stat -f -c %T /run/user/1000/doc` says `tmpfs`). Run
  `systemctl --user restart xdg-document-portal.service`. The usual cause is
  a private D-Bus session (`dbus-run-session`) that ran Shotter, or anything
  else that starts the portals, with the desktop's `XDG_RUNTIME_DIR`: its
  documents portal takes over `/run/user/1000/doc` and unmounts it on
  leaving. `scripts/headless.sh` sets its own folders first for this reason;
  `dbus-run-session -- cargo test` starts no portal and is safe.
