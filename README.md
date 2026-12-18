# clipview

Visual clipboard viewer CLI for Windows — see exactly what is on the
clipboard, in the formats [clipin](https://github.com/Ziggyware/clipin-cli)
writes and [clipout](https://github.com/Ziggyware/clipout-cli) extracts.

Modern TUI (ratatui + crossterm): alternate screen, truecolor, mouse
wheel, syntax highlighting, line numbers, search, and half-block
truecolor image rendering directly in the terminal.

```powershell
clipview                  # view the clipboard
clipview --file bundle.txt
Get-Content bundle.txt | clipview
clipview --dump           # summary only, no TUI
```

## Keys

| Key | Action |
|---|---|
| `q` / `Esc` | quit |
| `↑` `↓` / `j` `k` | select entry |
| `PgUp` / `PgDn` / space | scroll preview |
| `g` / `G` | top / bottom |
| `/` | search titles + contents |
| `1`–`9` | jump to entry |
| `r` | reload clipboard |
| mouse wheel | scroll preview |

## Supported clipboard data

- **clipin LLM bundles** — manifest header, per-file entries with symbol
  index, Base64 PDF/image blocks, omitted-files footer
- **clipout fenced blocks** — filename + fenced content, any fence length
- **Text encodings** — CF_UNICODETEXT (UTF-16LE), CF_TEXT/CF_OEMTEXT
  (Windows-1252), UTF-8/16/32 BOMs in files and stdin
- **Base64 and data URIs** — decoded and sniffed (PDF, PNG, JPEG, GIF,
  BMP, WebP, ZIP)
- **Images** — CF_DIB / CF_DIBV5 from the clipboard, rendered as
  half-block truecolor; PNG/JPEG/GIF/BMP/WebP from Base64/files
- **PDF** — page count, title/author/creator metadata, hex preview
- **CF_HTML, CF_RTF** — registered formats, shown as source
- **CF_HDROP** — Explorer file-drops, each file opened as an entry
- **Format inventory** — every clipboard format present, by name
- JSON, HTML, CSV, Markdown and code get syntax highlighting

## Build

```powershell
cargo build --release
```

Binary: `target\release\clipview.exe`. Clipboard reading is Windows-only;
`--file` and stdin work anywhere.

## License

MIT
