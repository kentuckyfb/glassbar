# GlassBar

A small, floating glass dock that replaces the Windows 11 taskbar. Written in Rust.

![GlassBar dock and calendar](docs/calendar.png)

## Get started

1. Open the [latest release](../../releases/latest) and download **`glassbar.exe`**. That one file is the whole app.
2. Move it somewhere it can stay, for example `C:\Users\<you>\AppData\Local\Programs\GlassBar\`.
3. Double-click it. The Windows taskbar hides and the dock appears at the bottom center of the screen.
   - If Windows SmartScreen warns you, click **More info**, then **Run anyway**. The exe is not signed.
4. To start it automatically when you sign in, right-click an empty part of the dock and tick **Start with Windows**.

### Using the dock

| Click | Does |
|---|---|
| Four tiles | Start menu |
| Magnifier | Search |
| App icon | Focus it, minimize it, or cycle its windows. Middle-click opens a new window. Right-click to pin, unpin or close. |
| `^` | Hidden tray icons |
| Network / volume | Quick Settings |
| Clock | Calendar. Scroll to change month. **Notifications** is at the bottom. |

### Getting the normal taskbar back

Right-click empty dock space and choose **Quit GlassBar**. If it was force-closed instead, run `glassbar.exe --restore`.

## Build from source

You need Rust 1.86 or newer.

```sh
git clone https://github.com/kentuckyfb/glassbar
cd glassbar
cargo build --release   # target/release/glassbar.exe
```

## Notes

- It uses about 0% CPU when idle. It only redraws when windows change or the clock ticks over, and it uses roughly 75 MB of RAM.
- Quick Settings, notifications and tray icons are the Windows ones, moved to the center above the dock.
- GlassBar only covers the primary monitor. It is tested on Windows 11.

## License

[MIT](LICENSE)
