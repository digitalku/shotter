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
  running anything that captures, and prefer the test hooks and offscreen
  snapshots.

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
`cargo run -- video.mp4` the trimmer.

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
- **Wayland limits, accepted:** no border around a recorded area (no overlay
  windows), no keystroke overlay, no always-on-top pins. Global shortcuts are
  still to come.

## Flatpak

- `packaging/flatpak/build-local.sh` builds the working tree and installs it
  from the local remote `shotter-local`.
- `packaging/flatpak/build-release.sh` builds a release, and refuses unless the
  tree is clean, `HEAD` is the tag `v<version>` from `Cargo.toml`, and
  `com.digitalku.shotter.metainfo.xml` has a `<release>` for that version. A
  release therefore bumps `Cargo.toml`, adds the metainfo release, commits and
  tags. Publishing continues in `~/Projects/software/Linux/digitalku-flatpak`:
  follow its `CLAUDE.md` and `RELEASING.md`, whose rules (GPG, upload) apply.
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
  `systemctl --user restart xdg-document-portal.service`.
