# GlassBar

A minimal, floating dock that replaces the Windows 11 taskbar. Written in Rust.

![GlassBar dock](docs/dock.png)

GlassBar hides the stock taskbar and puts a small rounded dock in the bottom center of the screen. It uses the same acrylic glass as the Windows flyouts, and it follows your light/dark theme and accent color.

## Features

- **Centered, floating dock:** launcher, search, pinned and running apps, hidden tray icons, quick settings and a clock, in one pill.
- **Real app icons** with indicators: an accent bar for the focused app, a dot for apps that are running.
- **Click** to focus. Click again to minimize. Click an app with several windows to cycle through them.
- **Middle-click** opens a new window. **Right-click** to pin, unpin or close.
- **Calendar panel** that slides up from the dock when you click the clock.
- **Windows flyouts are centered.** Quick Settings, notifications, the hidden-icons tray and Start open above the dock instead of in a corner.
- **Native, theme-aware right-click menus.**
- **Gets out of the way:** it drops behind fullscreen games and videos, and maximized windows stop above it.

## Install

Download `glassbar.exe` from the [latest release](../../releases/latest) and run it. Nothing gets installed.

To start it with Windows, right-click empty dock space and tick **Start with Windows**. Put `glassbar.exe` somewhere permanent first, since the entry points at the exe where it runs.

### Build from source

You need Rust 1.86 or newer.

```sh
git clone https://github.com/kentuckyfb/glassbar
cd glassbar
cargo build --release
# target/release/glassbar.exe
```

## Usage

| Where | Action |
|---|---|
| Launcher (four tiles) | Start menu |
| Magnifier | Search |
| App icon | Focus / minimize / cycle windows |
| App icon, middle-click | New window |
| App icon, right-click | Pin, unpin, close |
| `^` | Hidden tray icons |
| Network / volume / battery | Quick Settings |
| Clock | Calendar; its **Notifications** button opens the notification center |
| Empty dock space, right-click | Task Manager, Personalization, **Start with Windows**, **Quit GlassBar** |

Pinned apps are stored as one executable path per line in `%APPDATA%\GlassBar\pinned.txt`.

### Getting the normal taskbar back

Choose **Quit GlassBar** from the right-click menu. This restores the Windows taskbar exactly as it was. If GlassBar was killed instead, for example from Task Manager, run:

```sh
glassbar.exe --restore
```

## Performance

GlassBar is event-driven. It listens to Windows focus, open/close and minimize events through `SetWinEventHook` and doesn't poll.

- When nothing is happening it uses no CPU. It wakes once per minute for the clock, and every 5 seconds for a cheap health check.
- Animations are capped at 60 fps and only run while something is moving.
- Icons are extracted once and cached, and freed when an app closes.
- The calendar window only exists while it's open.
- It is a single ~3.5 MB executable. Release builds use LTO, one codegen unit and `panic = "abort"`.

## How it works

- The UI is [egui](https://github.com/emilk/egui) on OpenGL (glow), in a borderless, transparent, always-on-top window exactly the size of the dock.
- The background is DWM acrylic, with rounded corners from DWM.
- To replace the taskbar, GlassBar sets the stock taskbar to auto-hide, hides it, and registers itself as an *app bar* (`SHAppBarMessage`). Windows then keeps maximized windows clear of the dock.
- Everything platform-specific is in [`src/sys.rs`](src/sys.rs), on top of `windows-sys`.

## Limitations

- GlassBar only replaces the taskbar on the primary monitor. Taskbars on other monitors are set to auto-hide.
- Tray icons are opened through the Windows overflow flyout. They aren't drawn by GlassBar.
- The notification center is still the Windows one, so it slides in with Windows' own animation.
- Built and tested on Windows 11.

## License

[MIT](LICENSE)
