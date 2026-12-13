//! Resizable In-Terminal Video Box & Split-Screen renderer (`vo=kitty` / `vo=tct` / GPU Split Overlay).
//!
//! - 100% transparent terminal chrome (`Color::Reset`) outside the video frame & behind text
//! - Interactive draggable Split Screen partition divider (`┃` / `━`) extendable from 24% to 78%
//! - Aspect-accurate 16:9 centering inside Split Screen panes so video never stretches
//! - Interactive YouTube-style scrub bar with live Buffer Health (`+Xs` ahead / `BUF`)
//! - Right-Click Context Menu for layout, width presets, grow/shrink, and close

use crate::services::terminal_video::{TctPixelFrame, TerminalVideoFrame};
use crate::state::{
    AppState, TerminalVideoHit, TerminalVideoLayout, TerminalVideoMenuAction,
};
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget},
    Frame,
};

struct TctVideoWidget<'a> {
    frame: &'a TctPixelFrame,
}

impl<'a> Widget for TctVideoWidget<'a> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 || self.frame.width == 0 || self.frame.height == 0 {
            return;
        }
        let sw = self.frame.width as usize;
        let sh = self.frame.height as usize;
        let dw = area.width as usize;
        let dh_px = (area.height as usize) * 2;

        for row in 0..area.height as usize {
            let sy_top = ((row * 2) * sh / dh_px).min(sh.saturating_sub(1)) as u16;
            let sy_bot = ((row * 2 + 1) * sh / dh_px).min(sh.saturating_sub(1)) as u16;
            let y = area.y + row as u16;
            for col in 0..dw {
                let sx = (col * sw / dw).min(sw.saturating_sub(1)) as u16;
                let top = self.frame.pixel_at(sx, sy_top);
                let bot = self.frame.pixel_at(sx, sy_bot);
                let cell = &mut buf[(area.x + col as u16, y)];
                cell.set_symbol("▀");
                cell.set_fg(Color::Rgb(top[0], top[1], top[2]));
                cell.set_bg(Color::Rgb(bot[0], bot[1], bot[2]));
            }
        }
    }
}

fn fmt_mmss(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Compute aspect-accurate 16:9 sub-rect inside `area` respecting terminal cell pixel proportions.
pub fn fit_16_9_rect(area: Rect, font_size: (u16, u16)) -> Rect {
    if area.width == 0 || area.height == 0 {
        return area;
    }
    let fw = font_size.0.max(1) as f64;
    let fh = font_size.1.max(1) as f64;
    let box_w = area.width as f64 * fw;
    let box_h = area.height as f64 * fh;
    let target_aspect = 16.0 / 9.0;
    let box_aspect = box_w / box_h.max(1.0);
    let (fit_w, fit_h) = if box_aspect > target_aspect {
        let h = area.height;
        let w = ((box_h * target_aspect) / fw)
            .round()
            .clamp(1.0, area.width as f64) as u16;
        (w, h)
    } else {
        let w = area.width;
        let h = ((box_w / target_aspect) / fh)
            .round()
            .clamp(1.0, area.height as f64) as u16;
        (w, h)
    };
    let x = area.x + area.width.saturating_sub(fit_w) / 2;
    let y = area.y + area.height.saturating_sub(fit_h) / 2;
    Rect::new(x, y, fit_w, fit_h)
}

/// Menu items shown when right-clicking the Terminal Video Box or Split Partition Divider.
pub fn terminal_video_menu_items(
    paused: bool,
    layout: TerminalVideoLayout,
    is_gpu_overlay: bool,
) -> Vec<(&'static str, TerminalVideoMenuAction)> {
    let play_lbl = if paused {
        "▶  Resume Playback"
    } else {
        "⏸  Pause Playback"
    };
    let mut items = vec![
        (play_lbl, TerminalVideoMenuAction::TogglePlay),
        (
            if layout == TerminalVideoLayout::SplitRight {
                "●  Split Screen (Right)"
            } else {
                "   Split Screen (Right)"
            },
            TerminalVideoMenuAction::SetLayout(TerminalVideoLayout::SplitRight),
        ),
        (
            if layout == TerminalVideoLayout::SplitBottom {
                "●  Split Screen (Bottom)"
            } else {
                "   Split Screen (Bottom)"
            },
            TerminalVideoMenuAction::SetLayout(TerminalVideoLayout::SplitBottom),
        ),
    ];

    // Floating mode is for Terminal Video Box; GPU Split Overlay stays Split Right / Bottom
    // (native PiP via `p` already handles floating GPU windows).
    if !is_gpu_overlay {
        items.push((
            if layout == TerminalVideoLayout::Floating {
                "●  Floating Video Box"
            } else {
                "   Floating Video Box"
            },
            TerminalVideoMenuAction::SetLayout(TerminalVideoLayout::Floating),
        ));
    }

    if layout.is_split() || is_gpu_overlay {
        items.push((
            "   Split Width: Small (34%)",
            TerminalVideoMenuAction::SizePreset(34),
        ));
        items.push((
            "   Split Width: Balanced (48%)",
            TerminalVideoMenuAction::SizePreset(48),
        ));
        items.push((
            "   Split Width: Wide (62%)",
            TerminalVideoMenuAction::SizePreset(62),
        ));
        items.push((
            "   Split Width: Theatre (75%)",
            TerminalVideoMenuAction::SizePreset(75),
        ));
    } else {
        items.push(("   Size: Small (34%)", TerminalVideoMenuAction::SizePreset(34)));
        items.push((
            "   Size: Medium (52%)",
            TerminalVideoMenuAction::SizePreset(52),
        ));
        items.push((
            "   Size: Large (72%)",
            TerminalVideoMenuAction::SizePreset(72),
        ));
        items.push((
            "   Size: Max Theatre (94%)",
            TerminalVideoMenuAction::SizePreset(94),
        ));
    }
    items.push(("   Shrink (-8%)", TerminalVideoMenuAction::Shrink));
    items.push(("   Grow (+8%)", TerminalVideoMenuAction::Grow));
    items.push(("✕  Close Video Box", TerminalVideoMenuAction::Close));
    items
}

/// Split `full_area` into `(app_content_area, Option<(Option<divider_rect>, video_box_area)>)`
/// when Terminal Video Split-Screen or Floating Video Box is active.
pub fn compute_split_areas(
    full_area: Rect,
    state: &AppState,
) -> (Rect, Option<(Option<Rect>, Rect)>) {
    if !state.terminal_video.active {
        return (full_area, None);
    }
    let font_size = state.picker.map(|p| p.font_size).unwrap_or((10, 20));
    let pct = state.terminal_video.split_pct.clamp(24, 78);
    let effective_layout = if state.terminal_video.is_gpu_overlay
        && state.terminal_video.layout == TerminalVideoLayout::Floating
    {
        TerminalVideoLayout::SplitRight
    } else {
        state.terminal_video.layout
    };

    match effective_layout {
        TerminalVideoLayout::SplitRight => {
            if full_area.width < 60 {
                // Too narrow for side-by-side: auto-stack SplitBottom cleanly with 1-row divider
                let avail_h = full_area.height.saturating_sub(1);
                let vid_h = ((avail_h as u32 * pct as u32) / 100)
                    .clamp(8, avail_h.saturating_sub(8).max(8) as u32) as u16;
                let app_h = avail_h.saturating_sub(vid_h);
                let app_rect = Rect::new(full_area.x, full_area.y, full_area.width, app_h);
                let div_rect = Rect::new(full_area.x, full_area.y + app_h, full_area.width, 1);
                let vid_rect = Rect::new(full_area.x, full_area.y + app_h + 1, full_area.width, vid_h);
                (app_rect, Some((Some(div_rect), vid_rect)))
            } else {
                let avail_w = full_area.width.saturating_sub(1);
                let vid_w = ((avail_w as u32 * pct as u32) / 100)
                    .clamp(24, avail_w.saturating_sub(24).max(24) as u32) as u16;
                let app_w = avail_w.saturating_sub(vid_w);
                let app_rect = Rect::new(full_area.x, full_area.y, app_w, full_area.height);
                let div_rect = Rect::new(full_area.x + app_w, full_area.y, 1, full_area.height);
                let vid_rect = Rect::new(full_area.x + app_w + 1, full_area.y, vid_w, full_area.height);
                (app_rect, Some((Some(div_rect), vid_rect)))
            }
        }
        TerminalVideoLayout::SplitBottom => {
            let avail_h = full_area.height.saturating_sub(1);
            let vid_h = ((avail_h as u32 * pct as u32) / 100)
                .clamp(8, avail_h.saturating_sub(8).max(8) as u32) as u16;
            let app_h = avail_h.saturating_sub(vid_h);
            let app_rect = Rect::new(full_area.x, full_area.y, full_area.width, app_h);
            let div_rect = Rect::new(full_area.x, full_area.y + app_h, full_area.width, 1);
            let vid_rect = Rect::new(full_area.x, full_area.y + app_h + 1, full_area.width, vid_h);
            (app_rect, Some((Some(div_rect), vid_rect)))
        }
        TerminalVideoLayout::Floating => {
            let Some(rect) = state
                .terminal_video
                .compute_floating_rect(full_area, font_size)
            else {
                return (full_area, None);
            };
            (full_area, Some((None, rect)))
        }
    }
}

/// Render the transparent interactive Split Screen partition divider (`┃` / `━`) with a 3-cell drag zone.
pub fn render_split_partition_divider(
    frame: &mut Frame,
    div_rect: Rect,
    state: &mut AppState,
) {
    let theme = state.theme();
    let emerald = Color::Rgb(52, 211, 153);
    let accent = if state.terminal_video.dragging_divider {
        theme.accent
    } else if state.terminal_video.focused {
        emerald
    } else {
        theme.primary
    };
    let is_vertical = div_rect.width == 1 && div_rect.height > 1;
    let buf = frame.buffer_mut();
    if is_vertical {
        let mid_y = div_rect.y + div_rect.height / 2;
        for y in div_rect.y..div_rect.y + div_rect.height {
            let is_handle = y.abs_diff(mid_y) <= 2;
            let sym = if is_handle { "┃" } else { "│" };
            let col = if is_handle || state.terminal_video.dragging_divider {
                accent
            } else {
                theme.border_idle
            };
            let cell = &mut buf[(div_rect.x, y)];
            cell.set_symbol(sym);
            cell.set_fg(col);
            cell.set_bg(Color::Reset);
        }
    } else {
        let mid_x = div_rect.x + div_rect.width / 2;
        for x in div_rect.x..div_rect.x + div_rect.width {
            let is_handle = x.abs_diff(mid_x) <= 3;
            let sym = if is_handle { "━" } else { "─" };
            let col = if is_handle || state.terminal_video.dragging_divider {
                accent
            } else {
                theme.border_idle
            };
            let cell = &mut buf[(x, div_rect.y)];
            cell.set_symbol(sym);
            cell.set_fg(col);
            cell.set_bg(Color::Reset);
        }
    }
    state.terminal_video.divider_rect = Some(div_rect);
    let grab_rect = if is_vertical {
        Rect::new(div_rect.x.saturating_sub(1), div_rect.y, 3, div_rect.height)
    } else {
        Rect::new(div_rect.x, div_rect.y.saturating_sub(1), div_rect.width, 3)
    };
    state
        .terminal_video
        .hitboxes
        .push((grab_rect, TerminalVideoHit::DividerDrag));
}

/// Render the In-Terminal Video Box (Kitty / TCT half-block / GPU Split Overlay dock).
pub fn render_terminal_video_box(
    frame: &mut Frame,
    div_rect: Option<Rect>,
    box_area: Rect,
    state: &mut AppState,
    occluded: bool,
) {
    state.terminal_video.hitboxes.clear();
    state.terminal_video.divider_rect = None;

    if occluded || !state.terminal_video.active || box_area.width < 16 || box_area.height < 6 {
        state.terminal_video.box_rect = None;
        state.terminal_video.last_video_viewport = None;
        return;
    }

    let is_split = div_rect.is_some();
    if let Some(dr) = div_rect {
        render_split_partition_divider(frame, dr, state);
    }

    state.terminal_video.box_rect = Some(box_area);
    frame.render_widget(Clear, box_area);

    let theme = state.theme();
    let emerald = Color::Rgb(52, 211, 153);
    let amber = Color::Rgb(251, 191, 36);
    let danger = Color::Rgb(248, 113, 113);

    let focused = state.terminal_video.focused;
    let border_col = if focused { emerald } else { theme.border_idle };
    let mode_tag = if state.terminal_video.is_gpu_overlay {
        "GPU SPLIT"
    } else {
        match state.terminal_video.layout {
            TerminalVideoLayout::SplitRight => "SPLIT RIGHT",
            TerminalVideoLayout::SplitBottom => "SPLIT BOTTOM",
            TerminalVideoLayout::Floating => "FLOAT BOX",
        }
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_col));
    let inner = block.inner(box_area);
    frame.render_widget(block, box_area);
    if inner.width < 10 || inner.height < 3 {
        state.terminal_video.last_video_viewport = None;
        return;
    }

    // 1. Clean transparent top header border:
    //    Left: " ▶ SPLIT RIGHT Title [FOCUSED] "   Right: " Drag ┃ · Right-Click: Menu "
    let focus_tag = if focused { " [FOCUSED]" } else { "" };
    let hint_str = if box_area.width >= 56 {
        if is_split {
            " Drag ┃ · Right-Click: Menu "
        } else {
            " Drag Top · Right-Click: Menu "
        }
    } else if box_area.width >= 36 {
        " Right-Click: Menu "
    } else {
        ""
    };
    let hint_w = hint_str.chars().count() as u16;
    let prefix = format!(" ▶ {mode_tag} ");
    let title_budget = box_area
        .width
        .saturating_sub(
            hint_w
                + prefix.chars().count() as u16
                + focus_tag.chars().count() as u16
                + 3,
        )
        .max(6) as usize;
    let title_trunc = crate::ui::bidi::truncate_to_width(&state.terminal_video.title, title_budget);
    let mut header_spans = vec![
        Span::styled(
            prefix,
            Style::default().fg(border_col).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            title_trunc,
            Style::default()
                .fg(if focused { theme.text } else { theme.text_dim })
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if !focus_tag.is_empty() {
        header_spans.push(Span::styled(
            focus_tag,
            Style::default().fg(emerald).add_modifier(Modifier::BOLD),
        ));
    }
    header_spans.push(Span::raw(" "));
    let title_rect = Rect::new(
        box_area.x.saturating_add(1),
        box_area.y,
        box_area.width.saturating_sub(hint_w + 2).max(1),
        1,
    );
    frame.render_widget(Paragraph::new(Line::from(header_spans)), title_rect);
    if !hint_str.is_empty() {
        let hx = box_area.x + box_area.width.saturating_sub(hint_w + 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                hint_str,
                Style::default().fg(theme.text_dim),
            ))),
            Rect::new(hx, box_area.y, hint_w, 1),
        );
    }

    state
        .terminal_video
        .hitboxes
        .push((box_area, TerminalVideoHit::BoxBody));
    if !is_split {
        state.terminal_video.hitboxes.push((
            Rect::new(box_area.x, box_area.y, box_area.width, 1),
            TerminalVideoHit::TitleDrag,
        ));
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(1)])
        .split(inner);

    let font_size = state.picker.map(|p| p.font_size).unwrap_or((10, 20));
    let viewport = fit_16_9_rect(rows[0], font_size);
    let menu_open = state.terminal_video.context_menu.is_some();
    state.terminal_video.last_video_viewport = if menu_open { None } else { Some(viewport) };

    if state.terminal_video.is_gpu_overlay {
        let status_txt = if menu_open {
            "GPU Overlay Paused for Menu"
        } else if state.live_playback.paused_for_cache {
            "GPU Split Overlay · Buffering stream..."
        } else {
            "◈ GPU Split Overlay (100% Hardware Accelerated)"
        };
        let cy = rows[0].y + rows[0].height / 2;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                status_txt,
                Style::default().fg(theme.text_dim),
            )))
            .alignment(Alignment::Center),
            Rect::new(rows[0].x, cy, rows[0].width, 1),
        );
    } else if let Some(vframe) = state.terminal_video.slot.snapshot() {
        match vframe {
            TerminalVideoFrame::Tct(tct) => {
                frame.render_widget(TctVideoWidget { frame: &tct }, viewport);
            }
            TerminalVideoFrame::Kitty(_) => {
                // Placed atomically post-draw inside `viewport` (space outside remains transparent)
            }
        }
    } else {
        let cy = rows[0].y + rows[0].height / 2;
        let status_txt = if state.live_playback.paused_for_cache {
            "◈ Buffering stream..."
        } else {
            "◈ Loading video into Terminal Box..."
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                status_txt,
                Style::default().fg(theme.text_dim),
            )))
            .alignment(Alignment::Center),
            Rect::new(rows[0].x, cy, rows[0].width, 1),
        );
    }

    // 2. Interactive YouTube-style bottom transport & scrub bar with Buffer Health:
    //    [▶/⏸] ━━●━━━────── 04:12/24:00 +42s [◫] [✕] ◢
    let bar_rect = rows[1];
    let paused = state.terminal_video.paused;
    let play_lbl = if paused { " ▶ " } else { " ⏸ " };
    let pos = state.live_playback.last_time_pos;
    let dur = state.live_playback.last_duration;
    let ahead = state.live_playback.cache_duration_secs.max(0.0);

    let time_str = if dur > 0.5 {
        format!(" {}/{} ", fmt_mmss(pos), fmt_mmss(dur))
    } else {
        format!(" {} ", fmt_mmss(pos))
    };
    let buf_badge = if bar_rect.width >= 50 {
        if state.live_playback.paused_for_cache {
            " BUF ".to_string()
        } else if state.live_playback.is_offline_local {
            " LOCAL ".to_string()
        } else if ahead >= 1.0 {
            format!(" +{}s ", ahead.round() as u64)
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let lay_lbl = if bar_rect.width >= 38 { " [◫]" } else { "" };
    let close_lbl = " [✕]";
    let handle_str = if is_split { "" } else { " ◢" };

    let left_w = play_lbl.chars().count() as u16;
    let right_w = (time_str.chars().count()
        + buf_badge.chars().count()
        + lay_lbl.chars().count()
        + close_lbl.chars().count()
        + handle_str.chars().count()) as u16;
    let bar_w = bar_rect.width.saturating_sub(left_w + right_w + 1);

    let play_rect = Rect::new(bar_rect.x, bar_rect.y, left_w.min(bar_rect.width), 1);
    let scrub_rect = Rect::new(bar_rect.x + left_w, bar_rect.y, bar_w, 1);
    let played_ratio = if dur > 0.5 {
        (pos / dur).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let buffered_ratio = if dur > 0.5 {
        ((pos + ahead) / dur).clamp(played_ratio, 1.0)
    } else {
        played_ratio
    };
    let bar_len = bar_w as usize;
    let played_cols = ((bar_len as f64 * played_ratio).round() as usize).min(bar_len);
    let buffered_end = ((bar_len as f64 * buffered_ratio).round() as usize)
        .max(played_cols)
        .min(bar_len);

    let mut bar_spans = vec![Span::styled(
        play_lbl,
        Style::default()
            .fg(if paused { amber } else { emerald })
            .add_modifier(Modifier::BOLD),
    )];
    if bar_len > 2 {
        let knob_pos = played_cols.min(bar_len.saturating_sub(1));
        let left_track = "━".repeat(knob_pos);
        let buf_start = (knob_pos + 1).min(bar_len);
        let buf_len = buffered_end.saturating_sub(buf_start);
        let buf_track = "━".repeat(buf_len);
        let unbuf_len = bar_len.saturating_sub(buf_start + buf_len);
        let right_track = "─".repeat(unbuf_len);

        if !left_track.is_empty() {
            bar_spans.push(Span::styled(left_track, Style::default().fg(theme.primary)));
        }
        bar_spans.push(Span::styled(
            "●",
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ));
        if !buf_track.is_empty() {
            bar_spans.push(Span::styled(
                buf_track,
                Style::default().fg(Color::Rgb(165, 178, 200)),
            ));
        }
        if !right_track.is_empty() {
            bar_spans.push(Span::styled(right_track, Style::default().fg(theme.border_idle)));
        }
    }
    bar_spans.push(Span::styled(time_str, Style::default().fg(theme.text)));
    if !buf_badge.is_empty() {
        let buf_col = if state.live_playback.paused_for_cache {
            amber
        } else {
            emerald
        };
        bar_spans.push(Span::styled(buf_badge, Style::default().fg(buf_col)));
    }
    if !lay_lbl.is_empty() {
        bar_spans.push(Span::styled(lay_lbl, Style::default().fg(theme.primary)));
    }
    bar_spans.push(Span::styled(
        close_lbl,
        Style::default().fg(danger).add_modifier(Modifier::BOLD),
    ));
    if !handle_str.is_empty() {
        bar_spans.push(Span::styled(
            handle_str,
            Style::default()
                .fg(theme.secondary)
                .add_modifier(Modifier::BOLD),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(bar_spans)), bar_rect);

    state
        .terminal_video
        .hitboxes
        .push((play_rect, TerminalVideoHit::TogglePlay));
    if bar_w > 2 {
        state
            .terminal_video
            .hitboxes
            .push((scrub_rect, TerminalVideoHit::ScrubBar(scrub_rect)));
    }
    let handle_w = handle_str.chars().count() as u16;
    let close_w = close_lbl.chars().count() as u16;
    let lay_w = lay_lbl.chars().count() as u16;
    let close_x = bar_rect.right().saturating_sub(handle_w + close_w);
    state.terminal_video.hitboxes.push((
        Rect::new(close_x, bar_rect.y, close_w, 1),
        TerminalVideoHit::Close,
    ));
    if lay_w > 0 {
        let lay_x = close_x.saturating_sub(lay_w);
        state.terminal_video.hitboxes.push((
            Rect::new(lay_x, bar_rect.y, lay_w, 1),
            TerminalVideoHit::ToggleLayout,
        ));
    }
    if !is_split {
        let corner_rect = Rect::new(
            box_area.x + box_area.width.saturating_sub(3),
            box_area.y + box_area.height.saturating_sub(2),
            3.min(box_area.width),
            2.min(box_area.height),
        );
        state
            .terminal_video
            .hitboxes
            .push((corner_rect, TerminalVideoHit::ResizeCorner));
    }
}

/// Render the transparent Right-Click Context Menu for Terminal Video Box layout, sizing, and close.
pub fn render_terminal_video_context_menu(frame: &mut Frame, state: &mut AppState) {
    let Some(ref menu) = state.terminal_video.context_menu else {
        return;
    };
    let items = terminal_video_menu_items(
        state.terminal_video.paused,
        state.terminal_video.layout,
        state.terminal_video.is_gpu_overlay,
    );
    let menu_w: u16 = 34;
    let menu_h: u16 = (items.len() as u16 + 2).min(frame.area().height.saturating_sub(2));
    let max_x = frame.area().width.saturating_sub(menu_w);
    let max_y = frame.area().height.saturating_sub(menu_h);
    let mx = menu.x.min(max_x);
    let my = menu.y.min(max_y);
    let rect = Rect::new(mx, my, menu_w.min(frame.area().width), menu_h);
    let cur = menu.cursor.min(items.len().saturating_sub(1));

    let theme = state.theme();
    frame.render_widget(Clear, rect);
    let blk = Block::default()
        .title(Span::styled(
            " Terminal Video ",
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.primary));
    let inner = blk.inner(rect);
    frame.render_widget(blk, rect);

    let mut hitboxes = Vec::with_capacity(items.len());
    let mut lines = Vec::with_capacity(items.len());
    for (idx, (lbl, act)) in items.iter().enumerate().take(inner.height as usize) {
        let is_sel = idx == cur;
        let is_close = matches!(act, TerminalVideoMenuAction::Close);
        let row_y = inner.y + idx as u16;
        hitboxes.push((Rect::new(inner.x, row_y, inner.width, 1), *act));

        let fg = if is_close {
            Color::LightRed
        } else if is_sel {
            Color::Rgb(52, 211, 153)
        } else {
            theme.text
        };
        let mut st = Style::default().fg(fg);
        if is_sel {
            st = st.add_modifier(Modifier::BOLD);
        }
        let prefix = if is_sel { "▸" } else { " " };
        lines.push(Line::from(Span::styled(format!("{prefix}{lbl}"), st)));
    }
    frame.render_widget(Paragraph::new(lines), inner);

    if let Some(ref mut m) = state.terminal_video.context_menu {
        m.hitboxes = hitboxes;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::terminal_video::TctPixelFrame;
    use ratatui::{backend::TestBackend, Terminal};
    use std::sync::Arc;

    #[test]
    fn test_split_screen_divider_aspect_and_context_menu() {
        let mut state = AppState::new();
        state.terminal_video.active = true;
        state.terminal_video.layout = TerminalVideoLayout::SplitRight;
        state.terminal_video.split_pct = 72;
        state.terminal_video.title = "Frieren · Ep 01".to_string();
        state.terminal_video.focused = true;
        state.live_playback.cache_duration_secs = 24.0;
        state.live_playback.last_time_pos = 42.0;
        state.live_playback.last_duration = 1440.0;
        state.terminal_video.slot.publish(TerminalVideoFrame::Tct(Arc::new(
            TctPixelFrame {
                width: 4,
                height: 4,
                rgb: vec![[40, 180, 120]; 16],
            },
        )));

        let full = Rect::new(0, 0, 120, 34);
        let (app_area, video_opt) = compute_split_areas(full, &state);
        let (div_opt, video_area) = video_opt.expect("split video pane should exist");
        let div_rect = div_opt.expect("split divider should exist");
        assert!(app_area.width > 0 && video_area.width > app_area.width);
        assert_eq!(app_area.width + div_rect.width + video_area.width, full.width);

        let backend = TestBackend::new(120, 34);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_terminal_video_box(f, Some(div_rect), video_area, &mut state, false))
            .unwrap();
        let buf = terminal.backend().buffer().clone();
        assert_eq!(buf[(div_rect.x, div_rect.y)].bg, Color::Reset);
        assert!(state
            .terminal_video
            .hitboxes
            .iter()
            .any(|(_, h)| *h == TerminalVideoHit::DividerDrag));
        let vp = state
            .terminal_video
            .last_video_viewport
            .expect("16:9 viewport should be recorded");
        // Verify pixel aspect ratio stays ~16:9 (within cell rounding tolerance)
        let ratio = (vp.width as f64 * 10.0) / (vp.height as f64 * 20.0);
        assert!(
            (ratio - (16.0 / 9.0)).abs() < 0.18,
            "unexpected aspect ratio: {ratio}"
        );

        let gpu_items = terminal_video_menu_items(false, TerminalVideoLayout::SplitRight, true);
        assert!(!gpu_items
            .iter()
            .any(|(_, a)| matches!(a, TerminalVideoMenuAction::SetLayout(TerminalVideoLayout::Floating))));
        let box_items = terminal_video_menu_items(false, TerminalVideoLayout::SplitRight, false);
        assert!(box_items
            .iter()
            .any(|(_, a)| matches!(a, TerminalVideoMenuAction::SizePreset(75))));
    }
}
