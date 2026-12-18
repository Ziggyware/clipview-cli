//! clipview — visual clipboard viewer.
//! Views whatever clipin put on the clipboard and whatever clipout can
//! extract: LLM fenced bundles (with manifest/symbols/omitted), plain and
//! encoded text (UTF-8/16/32, Windows-1252), Base64, data URIs, PDF,
//! images (DIB/DIBV5/bitmap, PNG/JPEG/GIF/BMP/WebP), CF_HTML, CF_RTF,
//! and Explorer file-drops (CF_HDROP).
//!
//! Modern TUI: alternate screen, truecolor, mouse, syntax highlighting,
//! half-block image rendering, search, keyboard navigation.

use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseEventKind};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::ExecutableCommand;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

// ---------------------------------------------------------------- model
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code)]
enum Kind { Text, Code, BundleFile, Image, Pdf, Binary, Html, Rtf, FileDrop, Manifest }

#[derive(Clone, Debug)]
struct Entry {
    title: String,
    kind: Kind,
    lang: String,
    text: String,
    bytes: Vec<u8>,
    meta: String,
}
impl Entry {
    fn new(title: &str, kind: Kind, lang: &str, text: String) -> Self {
        let meta = format!("{} chars · {} lines · ~{} tokens",
            text.chars().count(), text.lines().count(), est_tokens(&text));
        Self { title: title.into(), kind, lang: lang.into(), text, bytes: Vec::new(), meta }
    }
}

fn est_tokens(t: &str) -> usize {
    (t.chars().count().div_ceil(4)).max(t.split_whitespace().count() * 4 / 3)
}

// ---------------------------------------------------------------- decoding
fn decode_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) { return decode32(&bytes[4..], true); }
    if bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) { return decode32(&bytes[4..], false); }
    if bytes.starts_with(&[0xFF, 0xFE]) { return decode16(&bytes[2..], true); }
    if bytes.starts_with(&[0xFE, 0xFF]) { return decode16(&bytes[2..], false); }
    match std::str::from_utf8(bytes) {
        Ok(t) => t.to_string(),
        Err(_) => bytes.iter().map(|&b| cp1252(b)).collect(),
    }
}
fn decode16(b: &[u8], le: bool) -> String {
    let u: Vec<u16> = b.chunks_exact(2).map(|c|
        if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
    String::from_utf16_lossy(&u)
}
fn decode32(b: &[u8], le: bool) -> String {
    b.chunks_exact(4).map(|c| {
        let n = if le { u32::from_le_bytes([c[0],c[1],c[2],c[3]]) }
                else { u32::from_be_bytes([c[0],c[1],c[2],c[3]]) };
        char::from_u32(n).unwrap_or('\u{FFFD}')
    }).collect()
}
fn cp1252(b: u8) -> char {
    const H: [char; 32] = ['\u{20AC}','\u{0081}','\u{201A}','\u{0192}','\u{201E}','\u{2026}',
        '\u{2020}','\u{2021}','\u{02C6}','\u{2030}','\u{0160}','\u{2039}','\u{0152}','\u{008D}',
        '\u{017D}','\u{008F}','\u{0090}','\u{2018}','\u{2019}','\u{201C}','\u{201D}','\u{2022}',
        '\u{2013}','\u{2014}','\u{02DC}','\u{2122}','\u{0161}','\u{203A}','\u{0153}','\u{009D}',
        '\u{017E}','\u{0178}'];
    if (0x80..=0x9F).contains(&b) { H[(b - 0x80) as usize] } else { b as char }
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut table = [255u8; 256];
    for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".iter().enumerate() {
        table[*c as usize] = i as u8;
    }
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || clean.len() % 4 != 0 { return None; }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for ch in clean.chunks_exact(4) {
        let pad = ch.iter().filter(|&&c| c == b'=').count();
        let mut v = [0u8; 4];
        for i in 0..4 {
            if ch[i] == b'=' { v[i] = 0; }
            else { v[i] = table[ch[i] as usize]; if v[i] == 255 { return None; } }
        }
        let n = ((v[0] as u32) << 18) | ((v[1] as u32) << 12) | ((v[2] as u32) << 6) | v[3] as u32;
        out.push((n >> 16) as u8);
        if pad < 2 { out.push((n >> 8) as u8); }
        if pad < 1 { out.push(n as u8); }
    }
    Some(out)
}

fn sniff(bytes: &[u8]) -> (&'static str, Kind) {
    if bytes.starts_with(b"%PDF-") { return ("pdf", Kind::Pdf); }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { return ("png", Kind::Image); }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) { return ("jpeg", Kind::Image); }
    if bytes.starts_with(b"GIF8") { return ("gif", Kind::Image); }
    if bytes.starts_with(b"BM") { return ("bmp", Kind::Image); }
    if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" { return ("webp", Kind::Image); }
    if bytes.starts_with(b"PK\x03\x04") { return ("zip", Kind::Binary); }
    ("bin", Kind::Binary)
}

fn hex_dump(bytes: &[u8], max: usize) -> String {
    let mut out = String::new();
    for (i, ch) in bytes.iter().take(max).collect::<Vec<_>>().chunks(16).enumerate() {
        out.push_str(&format!("{:08x}  ", i * 16));
        for b in ch { out.push_str(&format!("{:02x} ", b)); }
        for _ in ch.len()..16 { out.push_str("   "); }
        out.push_str(" |");
        for b in ch { out.push(if (0x20..0x7f).contains(*b) { **b as char } else { '.' }); }
        out.push_str("|\n");
    }
    if bytes.len() > max { out.push_str(&format!("… {} more bytes\n", bytes.len() - max)); }
    out
}

fn pdf_summary(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let pages = raw.matches("/Type /Page").count().saturating_sub(raw.matches("/Type /Pages").count());
    let mut out = format!("PDF · {} bytes · ~{} page(s)\n", bytes.len(), pages.max(1));
    for key in ["/Title", "/Author", "/Creator", "/Producer", "/CreationDate"] {
        if let Some(pos) = raw.find(key) {
            let tail = &raw[pos + key.len()..];
            if let Some(open) = tail.find('(') {
                if let Some(close) = tail[open..].find(')') {
                    out.push_str(&format!("{}: {}\n", &key[1..], &tail[open + 1..open + close]));
                }
            }
        }
    }
    out.push_str("\n--- hex ---\n");
    out.push_str(&hex_dump(bytes, 1024));
    out
}

// ---------------------------------------------------------------- parsing
fn lang_of(name: &str) -> String {
    Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("txt").to_ascii_lowercase()
}

/// Parse clipin LLM bundles (manifest, symbols:, fenced files, omitted),
/// clipout-style fenced blocks, data URIs, bare Base64, JSON/HTML/CSV.
fn parse_text(text: &str, source: &str) -> Vec<Entry> {
    let trimmed = text.trim();

    // data URI
    if let Some(rest) = trimmed.strip_prefix("data:") {
        if let Some((mime, data)) = rest.split_once(";base64,") {
            if let Some(bytes) = b64_decode(data) {
                let (ext, kind) = sniff(&bytes);
                let mut e = Entry::new(&format!("data URI ({})", mime), kind.clone(), ext,
                    if kind == Kind::Pdf { pdf_summary(&bytes) } else { hex_dump(&bytes, 2048) });
                e.bytes = bytes;
                e.meta = format!("{} · {} bytes", mime, e.bytes.len());
                return vec![e];
            }
        }
    }
    // bare Base64 (clipin --b64 / --raw PDF / image)
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() >= 64 && compact.len() % 4 == 0
        && compact.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
    {
        if let Some(bytes) = b64_decode(&compact) {
            let (ext, kind) = sniff(&bytes);
            if kind != Kind::Binary || ext == "zip" {
                let mut e = Entry::new(&format!("Base64 {}", ext), kind.clone(), ext,
                    if kind == Kind::Pdf { pdf_summary(&bytes) } else { hex_dump(&bytes, 2048) });
                e.bytes = bytes;
                e.meta = format!("base64 · {} bytes decoded", e.bytes.len());
                return vec![e];
            }
        }
    }

    // fenced bundle
    let lines: Vec<&str> = text.lines().collect();
    let mut entries = Vec::new();
    let mut i = 0usize;
    let mut preamble: Vec<&str> = Vec::new();
    while i < lines.len() {
        let line = lines[i].trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            let fence_char = line.chars().next().unwrap();
            let fence_len = line.chars().take_while(|&c| c == fence_char).count();
            let lang = line[fence_len..].trim().to_string();
            // filename = last non-empty preamble line that looks like a path
            let mut title = format!("block {}", entries.len() + 1);
            let mut symbols = String::new();
            for prev in preamble.iter().rev() {
                let p = prev.trim().trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ' ');
                if let Some(sym) = p.strip_prefix("symbols:") { symbols = sym.trim().to_string(); continue; }
                if !p.is_empty() && !p.starts_with('#') && !p.starts_with("- ") {
                    title = p.to_string();
                    break;
                }
            }
            let mut body: Vec<&str> = Vec::new();
            i += 1;
            while i < lines.len() {
                let l = lines[i].trim();
                let run = l.chars().take_while(|&c| c == fence_char).count();
                if run >= fence_len && l[run..].trim().is_empty() { break; }
                body.push(lines[i]);
                i += 1;
            }
            let content = body.join("\n");
            let entry = if lang == "base64" {
                match b64_decode(&content) {
                    Some(bytes) => {
                        let (ext, kind) = sniff(&bytes);
                        let mut e = Entry::new(&title, kind.clone(), ext,
                            if kind == Kind::Pdf { pdf_summary(&bytes) } else { hex_dump(&bytes, 2048) });
                        e.bytes = bytes;
                        e.meta = format!("base64 {} · {} bytes", ext, e.bytes.len());
                        e
                    }
                    None => Entry::new(&title, Kind::BundleFile, "base64", content),
                }
            } else {
                let file_lang = if lang.is_empty() { lang_of(&title) } else { lang.clone() };
                let mut e = Entry::new(&title, Kind::BundleFile, &file_lang, content);
                if !symbols.is_empty() { e.meta = format!("{} · symbols: {}", e.meta, symbols); }
                e
            };
            entries.push(entry);
            preamble.clear();
        } else {
            preamble.push(lines[i]);
        }
        i += 1;
    }
    if !entries.is_empty() {
        // manifest / omitted sections become their own entries
        let head: Vec<&str> = text.lines().take_while(|l| !l.trim().starts_with("```")).collect();
        if head.iter().any(|l| l.contains("clipin bundle") || l.starts_with("files:")) {
            entries.insert(0, Entry::new("manifest", Kind::Manifest, "md", head.join("\n")));
        }
        if let Some(pos) = text.find("## omitted") {
            entries.push(Entry::new("omitted", Kind::Manifest, "md", text[pos..].to_string()));
        }
        return entries;
    }

    // single document, classify
    let (kind, lang) = if trimmed.starts_with('{') || trimmed.starts_with('[') { (Kind::Code, "json") }
        else if trimmed.starts_with('<') { (Kind::Html, "html") }
        else if trimmed.starts_with("{\\rtf") { (Kind::Rtf, "rtf") }
        else if lines.len() > 1 && lines.iter().take(5).all(|l| l.matches(',').count() >= 2) { (Kind::Code, "csv") }
        else { (Kind::Text, "txt") };
    vec![Entry::new(source, kind, lang, text.to_string())]
}

fn entry_from_bytes(title: &str, bytes: Vec<u8>) -> Entry {
    let (ext, kind) = sniff(&bytes);
    if kind == Kind::Image || kind == Kind::Pdf || kind == Kind::Binary {
        let mut e = Entry::new(title, kind.clone(), ext,
            if kind == Kind::Pdf { pdf_summary(&bytes) } else { hex_dump(&bytes, 4096) });
        e.bytes = bytes;
        e.meta = format!("{} · {} bytes", ext, e.bytes.len());
        e
    } else {
        let text = decode_bytes(&bytes);
        let mut v = parse_text(&text, title);
        if v.len() == 1 { v.remove(0) } else {
            let mut e = Entry::new(title, Kind::Text, &lang_of(title), text);
            e.meta = format!("{} bundle entries inside", v.len());
            e
        }
    }
}

// ---------------------------------------------------------------- clipboard
#[cfg(windows)]
mod clip {
    use super::*;
    use std::ptr;
    use winapi::um::winbase::{GlobalLock, GlobalSize, GlobalUnlock};
    use winapi::um::winuser::{
        CloseClipboard, CountClipboardFormats, EnumClipboardFormats, GetClipboardData,
        GetClipboardFormatNameW, IsClipboardFormatAvailable, OpenClipboard,
    };
    pub const CF_TEXT: u32 = 1;
    pub const CF_BITMAP: u32 = 2;
    pub const CF_OEMTEXT: u32 = 7;
    pub const CF_DIB: u32 = 8;
    pub const CF_UNICODETEXT: u32 = 13;
    pub const CF_HDROP: u32 = 15;
    pub const CF_DIBV5: u32 = 17;

    struct Session;
    impl Session {
        fn open() -> Result<Self, String> {
            for _ in 0..20 {
                if unsafe { OpenClipboard(ptr::null_mut()) } != 0 { return Ok(Self); }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err("OpenClipboard failed (another app holds it?)".into())
        }
    }
    impl Drop for Session { fn drop(&mut self) { unsafe { CloseClipboard(); } } }

    fn format_name(fmt: u32) -> String {
        match fmt {
            CF_TEXT => "CF_TEXT".into(), CF_BITMAP => "CF_BITMAP".into(),
            CF_OEMTEXT => "CF_OEMTEXT".into(), CF_DIB => "CF_DIB".into(),
            CF_UNICODETEXT => "CF_UNICODETEXT".into(), CF_HDROP => "CF_HDROP".into(),
            CF_DIBV5 => "CF_DIBV5".into(),
            _ => {
                let mut buf = [0u16; 256];
                let n = unsafe { GetClipboardFormatNameW(fmt, buf.as_mut_ptr(), 256) };
                if n > 0 { String::from_utf16_lossy(&buf[..n as usize]) }
                else { format!("format {}", fmt) }
            }
        }
    }

    fn raw(fmt: u32) -> Option<Vec<u8>> {
        unsafe {
            if IsClipboardFormatAvailable(fmt) == 0 { return None; }
            let h = GetClipboardData(fmt);
            if h.is_null() { return None; }
            let size = GlobalSize(h);
            let p = GlobalLock(h) as *const u8;
            if p.is_null() || size == 0 { return None; }
            let v = std::slice::from_raw_parts(p, size).to_vec();
            GlobalUnlock(h);
            Some(v)
        }
    }

    pub fn read() -> Result<Vec<Entry>, String> {
        let _s = Session::open()?;
        let mut entries = Vec::new();
        // format inventory
        let mut formats = Vec::new();
        let mut fmt = 0u32;
        loop {
            fmt = unsafe { EnumClipboardFormats(fmt) };
            if fmt == 0 { break; }
            formats.push(format!("{} ({})", format_name(fmt), fmt));
        }
        let _ = unsafe { CountClipboardFormats() };
        entries.push(Entry::new("clipboard formats", Kind::Manifest, "txt",
            if formats.is_empty() { "(clipboard empty)".into() } else { formats.join("\n") }));

        if let Some(b) = raw(CF_UNICODETEXT) {
            let text = decode16(&b, true).trim_end_matches('\0').to_string();
            entries.extend(parse_text(&text, "clipboard text"));
        } else if let Some(b) = raw(CF_TEXT).or_else(|| raw(CF_OEMTEXT)) {
            let text = decode_bytes(&b).trim_end_matches('\0').to_string();
            entries.extend(parse_text(&text, "clipboard text (ANSI)"));
        }
        if let Some(b) = raw(CF_HDROP) {
            for path in parse_hdrop(&b) {
                match fs::read(&path) {
                    Ok(bytes) => {
                        let mut e = entry_from_bytes(&path, bytes);
                        e.meta = format!("file-drop · {}", e.meta);
                        entries.push(e);
                    }
                    Err(err) => entries.push(Entry::new(&path, Kind::FileDrop, "txt",
                        format!("(cannot read: {})", err))),
                }
            }
        }
        for (fmt, label) in [(CF_DIBV5, "CF_DIBV5 image"), (CF_DIB, "CF_DIB image")] {
            if let Some(b) = raw(fmt) {
                if let Some(bmp) = dib_to_bmp(&b) {
                    let mut e = Entry::new(label, Kind::Image, "bmp", hex_dump(&bmp, 1024));
                    e.meta = format!("{} · {} bytes BMP", label, bmp.len());
                    e.bytes = bmp;
                    entries.push(e);
                }
                break;
            }
        }
        // registered formats: HTML / RTF
        let mut fmt = 0u32;
        loop {
            fmt = unsafe { EnumClipboardFormats(fmt) };
            if fmt == 0 { break; }
            let name = format_name(fmt);
            if name == "HTML Format" {
                if let Some(b) = raw(fmt) {
                    entries.push(Entry::new("CF_HTML", Kind::Html, "html", decode_bytes(&b)));
                }
            } else if name == "Rich Text Format" {
                if let Some(b) = raw(fmt) {
                    entries.push(Entry::new("CF_RTF", Kind::Rtf, "rtf", decode_bytes(&b)));
                }
            }
        }
        Ok(entries)
    }

    fn parse_hdrop(b: &[u8]) -> Vec<String> {
        if b.len() < 20 { return Vec::new(); }
        let offset = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
        let wide = u32::from_le_bytes([b[16], b[17], b[18], b[19]]) != 0;
        let mut out = Vec::new();
        if wide {
            let units: Vec<u16> = b[offset..].chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            for part in units.split(|&u| u == 0) {
                if part.is_empty() { break; }
                out.push(String::from_utf16_lossy(part));
            }
        } else {
            for part in b[offset..].split(|&c| c == 0) {
                if part.is_empty() { break; }
                out.push(decode_bytes(part));
            }
        }
        out
    }

    fn dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
        if dib.len() < 40 { return None; }
        let header = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
        let bpp = u16::from_le_bytes([dib[14], dib[15]]) as usize;
        let colors = if bpp <= 8 { 1usize << bpp } else { 0 };
        let data_off = 14 + header + colors * 4;
        let mut bmp = Vec::with_capacity(14 + dib.len());
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&((14 + dib.len()) as u32).to_le_bytes());
        bmp.extend_from_slice(&[0, 0, 0, 0]);
        bmp.extend_from_slice(&(data_off as u32).to_le_bytes());
        bmp.extend_from_slice(dib);
        Some(bmp)
    }
}

#[cfg(not(windows))]
mod clip {
    use super::*;
    pub fn read() -> Result<Vec<Entry>, String> {
        Err("clipboard reading is Windows-only; use --file <path> or pipe stdin".into())
    }
}

// ---------------------------------------------------------------- rendering
const ACCENT: Color = Color::Rgb(0x7d, 0xa2, 0xf7);
const DIM: Color = Color::Rgb(0x56, 0x5f, 0x89);
const FG: Color = Color::Rgb(0xc0, 0xca, 0xf5);
const GREEN: Color = Color::Rgb(0x9e, 0xce, 0x6a);
const YELLOW: Color = Color::Rgb(0xe0, 0xaf, 0x68);
const RED: Color = Color::Rgb(0xf7, 0x76, 0x8e);
const CYAN: Color = Color::Rgb(0x7d, 0xcf, 0xff);

fn kind_icon(k: &Kind) -> &'static str {
    match k {
        Kind::Image => "▦", Kind::Pdf => "▤", Kind::BundleFile => "▣",
        Kind::Manifest => "☰", Kind::Html => "◈", Kind::Rtf => "¶",
        Kind::FileDrop => "⧉", Kind::Binary => "⬢", Kind::Code => "⌘",
        Kind::Text => "≡",
    }
}

fn highlight(line: &str, lang: &str) -> Vec<Span<'static>> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") || trimmed.starts_with('#') && lang != "md" {
        return vec![Span::styled(line.to_string(), Style::default().fg(DIM).add_modifier(Modifier::ITALIC))];
    }
    if lang == "md" && trimmed.starts_with('#') {
        return vec![Span::styled(line.to_string(), Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))];
    }
    const KW: &[&str] = &["fn","let","mut","pub","struct","enum","impl","trait","class","def",
        "function","return","if","else","for","while","match","const","static","async","await",
        "use","mod","import","from","new","void","int","bool","string","var","public","private",
        "protected","namespace","using","true","false","null","None","self","Self"];
    let mut spans = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    let flush = |cur: &mut String, spans: &mut Vec<Span<'static>>| {
        if cur.is_empty() { return; }
        let style = if KW.contains(&cur.as_str()) { Style::default().fg(ACCENT).add_modifier(Modifier::BOLD) }
            else if cur.chars().all(|c| c.is_ascii_digit() || c == '.') && cur.chars().any(|c| c.is_ascii_digit()) {
                Style::default().fg(YELLOW)
            } else { Style::default().fg(FG) };
        spans.push(Span::styled(std::mem::take(cur), style));
    };
    while let Some(c) = chars.next() {
        if c == '"' || c == '\'' || c == '`' {
            flush(&mut cur, &mut spans);
            let mut s = String::from(c);
            for n in chars.by_ref() { s.push(n); if n == c { break; } }
            spans.push(Span::styled(s, Style::default().fg(GREEN)));
        } else if c.is_alphanumeric() || c == '_' {
            cur.push(c);
        } else {
            flush(&mut cur, &mut spans);
            spans.push(Span::styled(c.to_string(), Style::default().fg(DIM)));
        }
    }
    flush(&mut cur, &mut spans);
    spans
}

/// Half-block truecolor image rendering: two vertical pixels per cell.
fn image_lines(bytes: &[u8], max_w: u32, max_h: u32) -> Option<Vec<Line<'static>>> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = img.resize(max_w.max(1), max_h.max(1) * 2, image::imageops::FilterType::Triangle)
        .to_rgb8();
    let (w, h) = img.dimensions();
    let mut lines = Vec::new();
    let mut y = 0;
    while y < h {
        let mut spans = Vec::new();
        for x in 0..w {
            let top = img.get_pixel(x, y);
            let bot = if y + 1 < h { *img.get_pixel(x, y + 1) } else { *top };
            spans.push(Span::styled("▀", Style::default()
                .fg(Color::Rgb(top[0], top[1], top[2]))
                .bg(Color::Rgb(bot[0], bot[1], bot[2]))));
        }
        lines.push(Line::from(spans));
        y += 2;
    }
    Some(lines)
}

struct App {
    entries: Vec<Entry>,
    selected: usize,
    scroll: u16,
    search: Option<String>,
    status: String,
}
impl App {
    fn visible(&self) -> Vec<usize> {
        match &self.search {
            None => (0..self.entries.len()).collect(),
            Some(q) if q.is_empty() => (0..self.entries.len()).collect(),
            Some(q) => {
                let q = q.to_ascii_lowercase();
                self.entries.iter().enumerate()
                    .filter(|(_, e)| e.title.to_ascii_lowercase().contains(&q)
                        || e.text.to_ascii_lowercase().contains(&q))
                    .map(|(i, _)| i).collect()
            }
        }
    }
}

fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    let rows = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(1), Constraint::Length(1)])
        .split(area);
    let total_tokens: usize = app.entries.iter().map(|e| est_tokens(&e.text)).sum();
    let header = Paragraph::new(Line::from(vec![
        Span::styled(" clipview ", Style::default().fg(Color::Black).bg(ACCENT).add_modifier(Modifier::BOLD)),
        Span::styled(format!("  {} entr{} · ~{} tokens  ", app.entries.len(),
            if app.entries.len() == 1 { "y" } else { "ies" }, total_tokens),
            Style::default().fg(FG)),
        Span::styled(app.status.clone(), Style::default().fg(YELLOW)),
    ])).block(Block::default().borders(Borders::ALL)
        .border_style(Style::default().fg(DIM)).title(" clipboard "));
    f.render_widget(header, rows[0]);

    let cols = Layout::default().direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(30), Constraint::Percentage(70)])
        .split(rows[1]);

    let visible = app.visible();
    let items: Vec<ListItem> = visible.iter().map(|&i| {
        let e = &app.entries[i];
        ListItem::new(Line::from(vec![
            Span::styled(format!("{} ", kind_icon(&e.kind)), Style::default().fg(CYAN)),
            Span::styled(e.title.clone(), Style::default().fg(FG)),
            Span::styled(format!("  {}", e.lang), Style::default().fg(DIM)),
        ]))
    }).collect();
    let mut state = ListState::default();
    state.select(visible.iter().position(|&i| i == app.selected));
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(DIM))
            .title(match &app.search {
                Some(q) => format!(" /{} ", q),
                None => " contents ".into(),
            }))
        .highlight_style(Style::default().bg(Color::Rgb(0x29, 0x2e, 0x42)).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶ ");
    f.render_stateful_widget(list, cols[0], &mut state);

    let entry = app.entries.get(app.selected);
    let (title, lines): (String, Vec<Line>) = match entry {
        None => (" preview ".into(), vec![Line::from("nothing selected")]),
        Some(e) => {
            let mut lines: Vec<Line> = Vec::new();
            if e.kind == Kind::Image && !e.bytes.is_empty() {
                if let Some(img) = image_lines(&e.bytes,
                    cols[1].width.saturating_sub(2) as u32,
                    cols[1].height.saturating_sub(4) as u32) {
                    lines.extend(img);
                    lines.push(Line::from(""));
                }
            }
            let width = e.text.lines().count().to_string().len();
            for (n, line) in e.text.lines().enumerate() {
                let mut spans = vec![Span::styled(
                    format!("{:>width$} ", n + 1, width = width), Style::default().fg(DIM))];
                spans.extend(highlight(line, &e.lang));
                lines.push(Line::from(spans));
            }
            (format!(" {} · {} ", e.title, e.meta), lines)
        }
    };
    let preview = Paragraph::new(lines)
        .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(DIM)).title(title))
        .wrap(Wrap { trim: false })
        .scroll((app.scroll, 0));
    f.render_widget(preview, cols[1]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled(" q quit · ↑↓/jk select · PgUp/PgDn scroll · g/G top/bottom · / search · r reload clipboard ",
            Style::default().fg(DIM)),
    ]));
    f.render_widget(footer, rows[2]);
    let _ = RED;
}

fn run_tui(mut app: App) -> io::Result<()> {
    enable_raw_mode()?;
    io::stdout().execute(EnterAlternateScreen)?;
    io::stdout().execute(crossterm::event::EnableMouseCapture)?;
    let mut term = Terminal::new(ratatui::backend::CrosstermBackend::new(io::stdout()))?;
    let result = (|| -> io::Result<()> {
        loop {
            term.draw(|f| draw(f, &app))?;
            match event::read()? {
                Event::Key(k) if k.kind != KeyEventKind::Release => {
                    if let Some(q) = &mut app.search {
                        match k.code {
                            KeyCode::Esc => app.search = None,
                            KeyCode::Enter => {
                                if let Some(&first) = app.visible().first() {
                                    app.selected = first; app.scroll = 0;
                                }
                                app.search = None;
                            }
                            KeyCode::Backspace => { q.pop(); }
                            KeyCode::Char(c) => q.push(c),
                            _ => {}
                        }
                        continue;
                    }
                    let visible = app.visible();
                    let pos = visible.iter().position(|&i| i == app.selected).unwrap_or(0);
                    match k.code {
                        KeyCode::Char('q') | KeyCode::Esc => break,
                        KeyCode::Char('/') => app.search = Some(String::new()),
                        KeyCode::Down | KeyCode::Char('j') => {
                            if pos + 1 < visible.len() { app.selected = visible[pos + 1]; app.scroll = 0; }
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            if pos > 0 { app.selected = visible[pos - 1]; app.scroll = 0; }
                        }
                        KeyCode::PageDown | KeyCode::Char(' ') => app.scroll = app.scroll.saturating_add(20),
                        KeyCode::PageUp => app.scroll = app.scroll.saturating_sub(20),
                        KeyCode::Char('g') => app.scroll = 0,
                        KeyCode::Char('G') => app.scroll = u16::MAX / 2,
                        KeyCode::Char('r') => match clip::read() {
                            Ok(entries) => {
                                app.entries = entries;
                                app.selected = 0; app.scroll = 0;
                                app.status = "reloaded".into();
                            }
                            Err(e) => app.status = e,
                        },
                        KeyCode::Char(c) if c.is_ascii_digit() => {
                            let n = c as usize - '1' as usize;
                            if n < visible.len() { app.selected = visible[n]; app.scroll = 0; }
                        }
                        _ => {}
                    }
                }
                Event::Mouse(m) => match m.kind {
                    MouseEventKind::ScrollDown => app.scroll = app.scroll.saturating_add(3),
                    MouseEventKind::ScrollUp => app.scroll = app.scroll.saturating_sub(3),
                    _ => {}
                },
                _ => {}
            }
        }
        Ok(())
    })();
    io::stdout().execute(crossterm::event::DisableMouseCapture)?;
    io::stdout().execute(LeaveAlternateScreen)?;
    disable_raw_mode()?;
    result
}

// ---------------------------------------------------------------- main
const HELP: &str = "\
clipview — visual clipboard viewer

USAGE
  clipview                 view the clipboard (TUI)
  clipview --file <path>   view a file / saved bundle instead
  cat bundle.txt | clipview
  clipview --dump          print a summary, no TUI

KEYS
  q/Esc quit · ↑↓/jk select · PgUp/PgDn scroll · g/G top/bottom
  / search · 1-9 jump · r reload clipboard · mouse wheel scroll

SUPPORTS
  clipin LLM bundles (manifest, symbols, omitted), fenced blocks,
  Base64, data URIs, PDF, images (half-block truecolor), JSON/HTML/
  CSV/RTF, CF_HTML, CF_HDROP file-drops, UTF-8/16/32 + Windows-1252
";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h" || a == "--h") {
        print!("{}", HELP);
        return;
    }
    let dump = args.iter().any(|a| a == "--dump");
    let file = args.windows(2).find(|w| w[0] == "--file").map(|w| w[1].clone());

    let entries = if let Some(path) = file {
        match fs::read(&path) {
            Ok(bytes) => {
                let text = decode_bytes(&bytes);
                let parsed = parse_text(&text, &path);
                if parsed.len() > 1 { parsed } else { vec![entry_from_bytes(&path, bytes)] }
            }
            Err(e) => { eprintln!("clipview: {}: {}", path, e); std::process::exit(1); }
        }
    } else if !atty_stdin() {
        let mut buf = Vec::new();
        let _ = io::stdin().read_to_end(&mut buf);
        if buf.is_empty() {
            match clip::read() { Ok(e) => e, Err(e) => { eprintln!("clipview: {}", e); std::process::exit(1); } }
        } else {
            parse_text(&decode_bytes(&buf), "stdin")
        }
    } else {
        match clip::read() { Ok(e) => e, Err(e) => { eprintln!("clipview: {}", e); std::process::exit(1); } }
    };

    if dump {
        for e in &entries {
            println!("{} {} [{}] {}", kind_icon(&e.kind), e.title, e.lang, e.meta);
        }
        return;
    }
    let app = App { entries, selected: 0, scroll: 0, search: None, status: String::new() };
    if let Err(e) = run_tui(app) {
        eprintln!("clipview: {}", e);
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn atty_stdin() -> bool {
    use std::os::windows::io::AsRawHandle;
    // GetFileType: FILE_TYPE_CHAR (2) = console
    #[link(name = "kernel32")]
    extern "system" { fn GetFileType(h: *mut std::ffi::c_void) -> u32; }
    unsafe { GetFileType(io::stdin().as_raw_handle()) == 2 }
}
#[cfg(not(windows))]
fn atty_stdin() -> bool {
    use std::os::unix::io::AsRawFd;
    unsafe { libc_isatty(io::stdin().as_raw_fd()) }
}
#[cfg(not(windows))]
unsafe fn libc_isatty(fd: i32) -> bool {
    extern "C" { fn isatty(fd: i32) -> i32; }
    isatty(fd) == 1
}
