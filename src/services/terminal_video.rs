//! Piped in-terminal video frame engine for Solus's Resizable Terminal Video Box & Split-Screen.
//!
//! Reads frames directly from `mpv`'s `stdout` pipe (zero PTY crates, zero `libmpv` C dependency):
//! - **Kitty mode (`mpv --vo=kitty`)**: Extracts only `\x1b_Ga=T...`..`\x1b_Gm=0;...\x1b\\` APC
//!   graphics frames, strips `mpv`'s global clear (`a=d;`) and terminal control escapes, and rewrites
//!   chunk 0 to dedicated image ID `i=999001,p=1,c=<cols>,r=<rows>,C=1,q=2` for flicker-free
//!   GPU-scaled live resizing without disturbing Solus's anime covers.
//! - **TCT mode (`mpv --vo=tct`)**: Parses `\x1b[?2026h`..`\x1b[?2026l` 24-bit half-block frames
//!   into a compact RGB pixel grid that nearest-neighbor scales cleanly into any box size across
//!   every terminal on Linux, macOS, and Windows.

#[cfg(target_os = "linux")]
use base64::Engine as _;
use ratatui::layout::Rect;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;

/// Dedicated Kitty graphics image ID reserved exclusively for Solus's Terminal Video Box.
/// Replacing `i=999_001,p=1` in-place (with NO `d=I` between frames) guarantees zero blank-frame flicker.
pub const TERMINAL_VIDEO_KITTY_ID: u32 = 999_001;

#[cfg(target_os = "linux")]
static NEXT_SHM_SEQ: AtomicU64 = AtomicU64::new(1);

/// Maximum buffered bytes before resetting an incomplete frame parser.
const MAX_ACCUM_BYTES: usize = 8 * 1024 * 1024;

/// Decoded RGB pixel frame produced by `mpv --vo=tct --vo-tct-algo=half-blocks`.
#[derive(Debug, Clone)]
pub struct TctPixelFrame {
    pub width: u16,
    pub height: u16,
    /// Row-major `width * height` RGB pixels (`height = tct_rows * 2`).
    pub rgb: Vec<[u8; 3]>,
}

impl TctPixelFrame {
    pub fn pixel_at(&self, x: u16, y: u16) -> [u8; 3] {
        if self.width == 0 || self.height == 0 {
            return [0, 0, 0];
        }
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        self.rgb
            .get(cy * self.width as usize + cx)
            .copied()
            .unwrap_or([0, 0, 0])
    }
}

/// Complete Kitty graphics APC frame extracted from `mpv --vo=kitty`.
#[derive(Debug)]
pub struct KittyApcFrame {
    /// Raw APC payloads between `\x1b_G` and `\x1b\\` (chunk 0 starts with `a=T,...;<base64>`).
    pub chunks: Vec<Vec<u8>>,
    /// True when this frame uses POSIX shared memory (`t=s`), which is always a single-chunk packet.
    pub is_shm: bool,
    /// Private `/dev/shm/solus-vid-...` snapshot copied from `mpv`'s SHM file so `mpv` and
    /// Ghostty/Kitty never race on the same SHM filename.
    owned_shm_path: Option<PathBuf>,
    /// True once emitted to the terminal (the terminal unlinks `t=s` SHM per Kitty spec).
    sent_to_terminal: AtomicBool,
}

impl Drop for KittyApcFrame {
    fn drop(&mut self) {
        if !self.sent_to_terminal.load(Ordering::Acquire) {
            if let Some(ref p) = self.owned_shm_path {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

impl KittyApcFrame {
    /// On Linux, copy `mpv`'s reused `/dev/shm/mpv-kitty-...` file into a private per-frame
    /// `/dev/shm/solus-vid-<pid>-<seq>` snapshot so `mpv` overwriting/recreating its SHM file
    /// never races with Ghostty/Kitty reading the frame.
    fn snapshot_shm_if_applicable(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if !self.is_shm || self.chunks.is_empty() {
                return;
            }
            let first = &self.chunks[0];
            let Some(semi_pos) = first.iter().position(|&b| b == b';') else {
                return;
            };
            let b64_name = &first[semi_pos + 1..];
            let Ok(raw_name) = base64::engine::general_purpose::STANDARD.decode(b64_name) else {
                return;
            };
            let Ok(name_str) = std::str::from_utf8(&raw_name) else {
                return;
            };
            let trimmed = name_str.trim_start_matches('/');
            if trimmed.is_empty() || trimmed.contains('/') {
                return;
            }
            let src_path = PathBuf::from("/dev/shm").join(trimmed);
            let seq = NEXT_SHM_SEQ.fetch_add(1, Ordering::Relaxed);
            let dst_name = format!("solus-vid-{}-{seq}", std::process::id());
            let dst_path = PathBuf::from("/dev/shm").join(&dst_name);
            if std::fs::copy(&src_path, &dst_path).is_ok() {
                let new_b64 = base64::engine::general_purpose::STANDARD
                    .encode(format!("/{dst_name}").as_bytes());
                let mut rebuilt = Vec::with_capacity(semi_pos + 1 + new_b64.len());
                rebuilt.extend_from_slice(&first[..=semi_pos]);
                rebuilt.extend_from_slice(new_b64.as_bytes());
                self.chunks[0] = rebuilt;
                self.owned_shm_path = Some(dst_path);
            }
        }
    }

    /// Write this frame atomically into `out` positioned at `area`, replacing `i=999_001,p=1`
    /// in-place with GPU cell scaling `c=w,r=h` (NO `d=I` between frames → zero flicker!).
    pub fn write_placed_in_place(&self, out: &mut impl Write, area: Rect) -> std::io::Result<()> {
        if self.chunks.is_empty() || area.width == 0 || area.height == 0 {
            return Ok(());
        }
        let first = &self.chunks[0];
        let Some(semi_pos) = first.iter().position(|&b| b == b';') else {
            return Ok(());
        };
        write!(out, "\x1b[{};{}H", area.y + 1, area.x + 1)?;
        let header_str = std::str::from_utf8(&first[..semi_pos]).unwrap_or("");
        let single_chunk = self.chunks.len() == 1;
        let mut kept_parts: Vec<&str> = Vec::with_capacity(8);
        for part in header_str.split(',') {
            let key = part.split('=').next().unwrap_or("");
            if matches!(key, "i" | "p" | "c" | "r" | "C" | "q" | "") {
                continue;
            }
            if single_chunk && key == "m" {
                continue;
            }
            kept_parts.push(part);
        }
        let rewritten_hdr = if kept_parts.is_empty() {
            format!(
                "a=T,i={TERMINAL_VIDEO_KITTY_ID},p=1,c={},r={},C=1,q=2",
                area.width, area.height
            )
        } else {
            format!(
                "{},i={TERMINAL_VIDEO_KITTY_ID},p=1,c={},r={},C=1,q=2",
                kept_parts.join(","),
                area.width,
                area.height
            )
        };

        out.write_all(b"\x1b_G")?;
        out.write_all(rewritten_hdr.as_bytes())?;
        out.write_all(&first[semi_pos..])?;
        out.write_all(b"\x1b\\")?;

        for chunk in &self.chunks[1..] {
            out.write_all(b"\x1b_G")?;
            out.write_all(chunk)?;
            out.write_all(b"\x1b\\")?;
        }
        self.sent_to_terminal.store(true, Ordering::Release);
        Ok(())
    }
}

/// Re-place the already-uploaded GPU texture `999_001` at a new `area` in-place.
pub fn place_existing_kitty_video(out: &mut impl Write, area: Rect) -> std::io::Result<()> {
    if area.width == 0 || area.height == 0 {
        return Ok(());
    }
    write!(
        out,
        "\x1b[{};{}H\x1b_Ga=p,i={TERMINAL_VIDEO_KITTY_ID},p=1,c={},r={},C=1,q=2\x1b\\",
        area.y + 1,
        area.x + 1,
        area.width,
        area.height
    )
}

/// Hide ONLY placement `p=1` of `999_001` while keeping its GPU image cached.
pub fn hide_kitty_video_placement(out: &mut impl Write) -> std::io::Result<()> {
    write!(
        out,
        "\x1b_Ga=d,d=i,i={TERMINAL_VIDEO_KITTY_ID},p=1,q=2\x1b\\"
    )
}

/// Delete the Terminal Video Box's dedicated Kitty image ID and free its GPU texture without touching covers.
pub fn clear_kitty_video(out: &mut impl Write) -> std::io::Result<()> {
    write!(out, "\x1b_Ga=d,d=I,i={TERMINAL_VIDEO_KITTY_ID},q=2\x1b\\")
}

#[derive(Debug, Clone)]
pub enum TerminalVideoFrame {
    Kitty(Arc<KittyApcFrame>),
    Tct(Arc<TctPixelFrame>),
}

/// Thread-safe single-slot mailbox holding only the latest decoded video frame.
#[derive(Debug, Default)]
pub struct LatestVideoSlot {
    latest: Mutex<Option<TerminalVideoFrame>>,
    seq: AtomicU64,
    dirty: AtomicBool,
    stream_ended: AtomicBool,
}

impl LatestVideoSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn publish(&self, frame: TerminalVideoFrame) {
        if let Ok(mut guard) = self.latest.lock() {
            *guard = Some(frame);
        }
        self.seq.fetch_add(1, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn mark_ended(&self) {
        self.stream_ended.store(true, Ordering::Release);
        self.dirty.store(true, Ordering::Release);
    }

    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub fn has_ended(&self) -> bool {
        self.stream_ended.load(Ordering::Acquire)
    }

    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> Option<TerminalVideoFrame> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }
}

/// Incremental parser for `mpv --vo=kitty` stdout streams.
#[derive(Debug, Default)]
pub struct KittyStreamParser {
    buf: Vec<u8>,
    current_chunks: Vec<Vec<u8>>,
    in_frame: bool,
}

impl KittyStreamParser {
    pub fn push_bytes(&mut self, data: &[u8], out_frames: &mut Vec<KittyApcFrame>) {
        if self.buf.len() + data.len() > MAX_ACCUM_BYTES {
            self.buf.clear();
            self.current_chunks.clear();
            self.in_frame = false;
        }
        self.buf.extend_from_slice(data);

        let mut cursor = 0usize;
        while cursor < self.buf.len() {
            let Some(rel_start) = find_subslice(&self.buf[cursor..], b"\x1b_G") else {
                let keep = self.buf.len().saturating_sub(2).max(cursor);
                self.buf.drain(..keep);
                return;
            };
            let apc_start = cursor + rel_start;
            let payload_start = apc_start + 3;
            let Some(rel_end) = find_subslice(&self.buf[payload_start..], b"\x1b\\") else {
                if apc_start > 0 {
                    self.buf.drain(..apc_start);
                }
                return;
            };
            let payload_end = payload_start + rel_end;
            let payload = self.buf[payload_start..payload_end].to_vec();
            self.process_apc_payload(&payload, out_frames);
            cursor = payload_end + 2;
        }

        if cursor > 0 {
            self.buf.drain(..cursor);
        }
    }

    fn process_apc_payload(&mut self, payload: &[u8], out_frames: &mut Vec<KittyApcFrame>) {
        let header = match payload.iter().position(|&b| b == b';') {
            Some(pos) => &payload[..pos],
            None => payload,
        };
        let Ok(hdr_str) = std::str::from_utf8(header) else {
            return;
        };

        let mut is_transmit = false;
        let mut is_delete = false;
        let mut is_shm = false;
        let mut more_chunks: Option<bool> = None;

        for kv in hdr_str.split(',') {
            if let Some((k, v)) = kv.split_once('=') {
                match k {
                    "a" if v == "T" || v == "t" => is_transmit = true,
                    "a" if v == "d" => is_delete = true,
                    "t" if v == "s" => is_shm = true,
                    "m" if v == "1" => more_chunks = Some(true),
                    "m" if v == "0" => more_chunks = Some(false),
                    _ => {}
                }
            }
        }

        if is_delete {
            return;
        }

        if is_transmit {
            self.current_chunks.clear();
            self.current_chunks.push(payload.to_vec());
            if more_chunks == Some(true) && !is_shm {
                self.in_frame = true;
            } else {
                self.in_frame = false;
                let chunks = std::mem::take(&mut self.current_chunks);
                let mut frame = KittyApcFrame {
                    chunks,
                    is_shm,
                    owned_shm_path: None,
                    sent_to_terminal: AtomicBool::new(false),
                };
                frame.snapshot_shm_if_applicable();
                out_frames.push(frame);
            }
        } else if self.in_frame {
            self.current_chunks.push(payload.to_vec());
            if more_chunks != Some(true) {
                self.in_frame = false;
                let chunks = std::mem::take(&mut self.current_chunks);
                out_frames.push(KittyApcFrame {
                    chunks,
                    is_shm: false,
                    owned_shm_path: None,
                    sent_to_terminal: AtomicBool::new(false),
                });
            }
        }
    }
}

/// Incremental parser for `mpv --vo=tct --vo-tct-algo=half-blocks` stdout streams.
#[derive(Debug)]
pub struct TctStreamParser {
    cols: u16,
    rows: u16,
    buf: Vec<u8>,
}

impl TctStreamParser {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.max(1),
            rows: rows.max(1),
            buf: Vec::with_capacity(64 * 1024),
        }
    }

    pub fn push_bytes(&mut self, data: &[u8], out_frames: &mut Vec<TctPixelFrame>) {
        if self.buf.len() + data.len() > MAX_ACCUM_BYTES {
            self.buf.clear();
        }
        self.buf.extend_from_slice(data);

        const SYNC_START: &[u8] = b"\x1b[?2026h";
        const SYNC_END: &[u8] = b"\x1b[?2026l";

        let mut cursor = 0usize;
        while cursor < self.buf.len() {
            let Some(rel_s) = find_subslice(&self.buf[cursor..], SYNC_START) else {
                let keep = self.buf.len().saturating_sub(SYNC_START.len()).max(cursor);
                self.buf.drain(..keep);
                return;
            };
            let body_start = cursor + rel_s + SYNC_START.len();
            let Some(rel_e) = find_subslice(&self.buf[body_start..], SYNC_END) else {
                let frame_start = cursor + rel_s;
                if frame_start > 0 {
                    self.buf.drain(..frame_start);
                }
                return;
            };
            let body_end = body_start + rel_e;
            if let Some(frame) =
                parse_tct_frame(&self.buf[body_start..body_end], self.cols, self.rows)
            {
                out_frames.push(frame);
            }
            cursor = body_end + SYNC_END.len();
        }

        if cursor > 0 {
            self.buf.drain(..cursor);
        }
    }
}

/// Parse a single `mpv --vo=tct --vo-tct-algo=half-blocks` frame payload into a `TctPixelFrame`.
pub fn parse_tct_frame(body: &[u8], cols: u16, rows: u16) -> Option<TctPixelFrame> {
    let w = cols.max(1) as usize;
    let h_cells = rows.max(1) as usize;
    let h_px = h_cells * 2;
    let mut rgb = vec![[0u8, 0u8, 0u8]; w * h_px];

    let mut cur_row: usize = 0;
    let mut cur_col: usize = 0;
    let mut fg: [u8; 3] = [0, 0, 0];
    let mut bg: [u8; 3] = [0, 0, 0];
    let mut painted_any = false;

    let mut i = 0usize;
    let n = body.len();
    while i < n {
        let b = body[i];
        if b == 0x1B && i + 1 < n && body[i + 1] == b'[' {
            let params_start = i + 2;
            let mut j = params_start;
            while j < n && !(0x40..=0x7E).contains(&body[j]) {
                j += 1;
            }
            if j >= n {
                break;
            }
            let final_byte = body[j];
            let params = &body[params_start..j];
            match final_byte {
                b'm' => apply_sgr_rgb(params, &mut fg, &mut bg),
                b'H' | b'f' => {
                    let (r1, c1) = parse_two_usize(params);
                    cur_row = r1.saturating_sub(1);
                    cur_col = c1.saturating_sub(1);
                }
                _ => {}
            }
            i = j + 1;
            continue;
        }

        if b == b'\n' {
            cur_row = cur_row.saturating_add(1);
            cur_col = 0;
            i += 1;
            continue;
        }
        if b == b'\r' {
            cur_col = 0;
            i += 1;
            continue;
        }

        // UTF-8 `▄` (U+2584)
        if b == 0xE2 && i + 2 < n && body[i + 1] == 0x96 && body[i + 2] == 0x84 {
            if cur_row < h_cells && cur_col < w {
                let top_y = cur_row * 2;
                rgb[top_y * w + cur_col] = bg;
                rgb[(top_y + 1) * w + cur_col] = fg;
                painted_any = true;
            }
            cur_col = cur_col.saturating_add(1);
            i += 3;
            continue;
        }

        // UTF-8 `▀` (U+2580)
        if b == 0xE2 && i + 2 < n && body[i + 1] == 0x96 && body[i + 2] == 0x80 {
            if cur_row < h_cells && cur_col < w {
                let top_y = cur_row * 2;
                rgb[top_y * w + cur_col] = fg;
                rgb[(top_y + 1) * w + cur_col] = bg;
                painted_any = true;
            }
            cur_col = cur_col.saturating_add(1);
            i += 3;
            continue;
        }

        if b == b' ' {
            if cur_row < h_cells && cur_col < w {
                let top_y = cur_row * 2;
                rgb[top_y * w + cur_col] = bg;
                rgb[(top_y + 1) * w + cur_col] = bg;
                painted_any = true;
            }
            cur_col = cur_col.saturating_add(1);
            i += 1;
            continue;
        }

        i += 1;
    }

    if !painted_any {
        return None;
    }

    Some(TctPixelFrame {
        width: cols.max(1),
        height: (rows.max(1)).saturating_mul(2),
        rgb,
    })
}

fn apply_sgr_rgb(params: &[u8], fg: &mut [u8; 3], bg: &mut [u8; 3]) {
    if params.is_empty() || params == b"0" {
        *fg = [0, 0, 0];
        *bg = [0, 0, 0];
        return;
    }
    let mut nums = [0u16; 12];
    let mut count = 0usize;
    let mut cur: u16 = 0;
    let mut has_digit = false;
    for &b in params {
        if b.is_ascii_digit() {
            cur = cur.saturating_mul(10).saturating_add((b - b'0') as u16);
            has_digit = true;
        } else if b == b';' || b == b':' {
            if count < nums.len() {
                nums[count] = if has_digit { cur } else { 0 };
                count += 1;
            }
            cur = 0;
            has_digit = false;
        }
    }
    if has_digit && count < nums.len() {
        nums[count] = cur;
        count += 1;
    }

    let mut idx = 0usize;
    while idx < count {
        match nums[idx] {
            0 => {
                *fg = [0, 0, 0];
                *bg = [0, 0, 0];
                idx += 1;
            }
            38 if idx + 4 < count && nums[idx + 1] == 2 => {
                *fg = [
                    nums[idx + 2].min(255) as u8,
                    nums[idx + 3].min(255) as u8,
                    nums[idx + 4].min(255) as u8,
                ];
                idx += 5;
            }
            48 if idx + 4 < count && nums[idx + 1] == 2 => {
                *bg = [
                    nums[idx + 2].min(255) as u8,
                    nums[idx + 3].min(255) as u8,
                    nums[idx + 4].min(255) as u8,
                ];
                idx += 5;
            }
            _ => idx += 1,
        }
    }
}

fn parse_two_usize(params: &[u8]) -> (usize, usize) {
    let mut first = 0usize;
    let mut second = 0usize;
    let mut in_second = false;
    for &b in params {
        if b.is_ascii_digit() {
            let d = (b - b'0') as usize;
            if in_second {
                second = second.saturating_mul(10).saturating_add(d);
            } else {
                first = first.saturating_mul(10).saturating_add(d);
            }
        } else if b == b';' {
            in_second = true;
        }
    }
    (first.max(1), second.max(1))
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Spawn a non-blocking tokio task reading `mpv`'s piped stdout into `slot`.
pub fn spawn_terminal_video_reader(
    mut stdout: tokio::process::ChildStdout,
    is_kitty: bool,
    tct_cols: u16,
    tct_rows: u16,
    slot: Arc<LatestVideoSlot>,
) -> tokio::task::AbortHandle {
    let handle = tokio::spawn(async move {
        let mut read_buf = vec![0u8; 64 * 1024];
        if is_kitty {
            let mut parser = KittyStreamParser::default();
            let mut frames = Vec::new();
            loop {
                match stdout.read(&mut read_buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        frames.clear();
                        parser.push_bytes(&read_buf[..n], &mut frames);
                        if let Some(last) = frames.pop() {
                            slot.publish(TerminalVideoFrame::Kitty(Arc::new(last)));
                        }
                    }
                }
            }
        } else {
            let mut parser = TctStreamParser::new(tct_cols, tct_rows);
            let mut frames = Vec::new();
            loop {
                match stdout.read(&mut read_buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        frames.clear();
                        parser.push_bytes(&read_buf[..n], &mut frames);
                        if let Some(last) = frames.pop() {
                            slot.publish(TerminalVideoFrame::Tct(Arc::new(last)));
                        }
                    }
                }
            }
        }
        slot.mark_ended();
    });
    handle.abort_handle()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tct_parser_extracts_rgb_pixels_and_ignores_terminal_escapes() {
        let mut parser = TctStreamParser::new(2, 2);
        let mut raw = Vec::new();
        raw.extend_from_slice(b"\x1b[?1003h\x1b[?25l\x1b[?1049h\x1b[2J");
        raw.extend_from_slice(b"\x1b[?2026h\x1b[1;1f");
        raw.extend_from_slice(b"\x1b[48;2;10;20;30m\x1b[38;2;40;50;60m");
        raw.extend_from_slice("▄".as_bytes());
        raw.extend_from_slice(b"\x1b[48;2;70;80;90m\x1b[38;2;100;110;120m");
        raw.extend_from_slice("▄".as_bytes());
        raw.extend_from_slice(b"\n\x1b[48;2;1;2;3m\x1b[38;2;4;5;6m");
        raw.extend_from_slice("▄".as_bytes());
        raw.extend_from_slice(b"\x1b[?2026l\x1b[?1003l\x1b[?25h");

        let mut frames = Vec::new();
        parser.push_bytes(&raw[..35], &mut frames);
        assert!(frames.is_empty());
        parser.push_bytes(&raw[35..], &mut frames);
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert_eq!((f.width, f.height), (2, 4));
        assert_eq!(f.pixel_at(0, 0), [10, 20, 30]);
        assert_eq!(f.pixel_at(0, 1), [40, 50, 60]);
        assert_eq!(f.pixel_at(1, 0), [70, 80, 90]);
        assert_eq!(f.pixel_at(1, 1), [100, 110, 120]);
        assert_eq!(f.pixel_at(0, 2), [1, 2, 3]);
        assert_eq!(f.pixel_at(0, 3), [4, 5, 6]);
    }

    #[test]
    fn test_kitty_parser_strips_global_delete_and_rewrites_isolated_id_and_size() {
        let mut parser = KittyStreamParser::default();
        let stream = concat!(
            "\x1b[?1003h\x1b[?25l",
            "\x1b_Ga=d;\x1b\\",
            "\x1b[0;0f",
            "\x1b_Ga=T,f=24,s=320,v=180,C=1,q=2,m=1;AAAA\x1b\\",
            "\x1b_Gm=1;BBBB\x1b\\",
            "\x1b_Gm=0;CCCC\x1b\\"
        )
        .as_bytes();

        let mut frames = Vec::new();
        parser.push_bytes(&stream[..25], &mut frames);
        assert!(frames.is_empty());
        parser.push_bytes(&stream[25..], &mut frames);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].chunks.len(), 3);

        let mut out = Vec::new();
        frames[0]
            .write_placed_in_place(&mut out, Rect::new(10, 5, 48, 16))
            .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(!s.contains("\x1b_Ga=d"));
        assert!(s.contains("\x1b[6;11H"));
        assert!(s.contains(&format!(
            "i={TERMINAL_VIDEO_KITTY_ID},p=1,c=48,r=16,C=1,q=2;AAAA"
        )));
        assert!(s.contains("\x1b_Gm=1;BBBB\x1b\\"));
        assert!(s.contains("\x1b_Gm=0;CCCC\x1b\\"));
    }

    #[test]
    fn test_kitty_shm_single_chunk_strips_stray_m1_and_emits_immediately() {
        let mut parser = KittyStreamParser::default();
        let stream = b"\x1b_Ga=d;\x1b\\\x1b[0;0f\x1b_Ga=T,t=s,f=24,s=1280,v=720,C=1,q=2,m=1;L21wdi1raXR0eS0x\x1b\\";
        let mut frames = Vec::new();
        parser.push_bytes(stream, &mut frames);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].is_shm);

        let mut out = Vec::new();
        frames[0]
            .write_placed_in_place(&mut out, Rect::new(40, 2, 60, 18))
            .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("t=s"));
        assert!(s.contains("s=1280,v=720"));
        assert!(s.contains(&format!(
            "i={TERMINAL_VIDEO_KITTY_ID},p=1,c=60,r=18,C=1,q=2;L21wdi1raXR0eS0x"
        )));
        assert!(!s.contains("m=1"), "SHM packet must not leave stray m=1: {s}");
    }
}
