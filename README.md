# RustPad

A fast, lightweight text and code editor for Windows, inspired by Notepad++ and written in Rust.

**[Download the latest RustPad.exe](https://github.com/WakfuYT/rustpad/releases/latest/download/RustPad.exe)**

No installer and nothing else to install. Download the exe and run it. RustPad checks for updates on startup and can update itself in one click.

> Windows may show "Windows protected your PC" the first time, because the exe is not code-signed. Click **More info**, then **Run anyway**.

## Features

**Editing**
- Syntax highlighting for about 75 languages, with indentation-based code folding
- Multiple cursors (Ctrl+click) and column selection (Alt+drag or Alt+Shift+arrows)
- Word auto-completion and automatic closing of brackets and quotes
- Encoding conversion: UTF-8, UTF-8 BOM, UTF-16 LE/BE, ANSI
- Line ending conversion: Windows (CRLF), Unix (LF), Mac (CR)

**Search**
- Find and replace with Normal, Extended (`\n`, `\t`, `\x41`) and Regular expression modes
- Regex supports capture groups, lookaround and backreferences; use `\1` or `$1` in replacements
- Find and replace in files across a folder, with file filters like `*.rs;*.txt`

**Workspace**
- Tabs, plus a split view (side by side or top and bottom) with synchronized scrolling
- Document Map for fast scrolling and a Document List for many open files
- Sessions: open tabs and unsaved changes are restored automatically, even after a crash
- Macros: record keystrokes and searches, replay them once, N times, or to the end of the file
- Dark and light themes, editor color themes and font size in the Style Configurator

**Tools**
- JSON format, minify and validate
- Compare the files in the two views line by line

## Keyboard shortcuts

| Action | Shortcut |
| --- | --- |
| New, Open, Save, Save As | Ctrl+N, Ctrl+O, Ctrl+S, Ctrl+Shift+S |
| Close tab, next/previous tab | Ctrl+W, Ctrl+Tab, Ctrl+Shift+Tab |
| Find, Replace, Find in Files | Ctrl+F, Ctrl+H, Ctrl+Shift+F |
| Find next, previous | F3, Shift+F3 |
| Go to line | Ctrl+G |
| Add a cursor | Ctrl+click |
| Column selection | Alt+drag, Alt+Shift+arrows |
| Duplicate line, delete line | Ctrl+D, Ctrl+Shift+L |
| Uppercase, lowercase | Ctrl+Shift+U, Ctrl+U |
| Force completion | Ctrl+Space |
| Record, play macro | Ctrl+Shift+R, Ctrl+Shift+P |
| Zoom in, out, reset | Ctrl+=, Ctrl+-, Ctrl+0 |

## Custom themes and languages

Settings > Open Themes/Syntaxes Folder opens `%APPDATA%\RustPad\data`. Put `.tmTheme` files in `themes` and `.sublime-syntax` files in `syntaxes`, then restart RustPad.

Settings, the session and unsaved-file backups are stored in the same folder.

## Building from source

Requirements: Windows 10 or 11.

Run `build.bat`. It installs the Visual C++ build tools and Rust if they are missing, builds a release, and puts the exe in `dist\RustPad.exe`.

Or, with Rust already installed:

```powershell
cargo build --release
```

## Releasing a new version

1. Change `version` in `Cargo.toml` (for example `0.1.0` to `0.2.0`).
2. Push to `main`.

GitHub Actions builds the exe, runs the tests, and publishes a release with `RustPad.exe` attached. Every installed copy of RustPad then offers the update on its next start.

## License

MIT. See [LICENSE](LICENSE).
