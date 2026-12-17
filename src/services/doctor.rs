//! `solus doctor` CLI diagnostics:
//! Probes external media tools with trimmed versions (`mpv`, `ani-cli`, `yt-dlp`, `ffmpeg`, `aria2c`),
//! side-effect-free terminal graphics classification (zero escape sequences written to stdout),
//! GPU / VO / Vulkan / Asahi VA-API hardware status, and active Config/DB paths.

use crate::api::player::{detect_dependencies, find_binary};
use crate::config::Config;
use crate::services::platform::{detect_device_profile, detect_player_capabilities};
#[cfg(unix)]
use ratatui_image::picker::Picker;

fn probe_cmd_version(bin: &str, arg: &str) -> Option<String> {
    let resolved = find_binary(bin)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| bin.to_string());
    std::process::Command::new(&resolved)
        .arg(arg)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            let text = if !o.stdout.is_empty() {
                String::from_utf8_lossy(&o.stdout).into_owned()
            } else {
                String::from_utf8_lossy(&o.stderr).into_owned()
            };
            text.lines().next().map(|l| l.trim().to_string())
        })
        .filter(|s| !s.is_empty())
}

/// Strip noisy copyright / build-target suffixes from tool `--version` first lines.
pub fn trim_version_line(raw: &str) -> String {
    let s = raw.split(" Copyright").next().unwrap_or(raw).trim();
    let s = s.split(" (stable").next().unwrap_or(s).trim();
    let s = s.split(" built with").next().unwrap_or(s).trim();
    s.to_string()
}

/// Side-effect-free terminal graphics protocol classification from environment variables.
pub fn classify_graphics_protocol(
    term_env: &str,
    term_prog: Option<&str>,
    has_kitty_window_id: bool,
    has_wezterm_exec: bool,
    in_tmux: bool,
    in_screen: bool,
    in_zellij: bool,
) -> &'static str {
    if in_tmux || in_screen || in_zellij {
        "Halfblocks (multiplexer)"
    } else if has_kitty_window_id
        || term_env.contains("kitty")
        || crate::should_force_ghostty_kitty(term_prog, Some(term_env), in_tmux, in_screen, in_zellij)
    {
        "Kitty Graphics"
    } else if has_wezterm_exec
        || term_prog.is_some_and(|p| p.eq_ignore_ascii_case("wezterm"))
        || term_prog.is_some_and(|p| p.eq_ignore_ascii_case("iTerm.app"))
    {
        "iTerm2 Inline Images"
    } else {
        "Halfblocks / Sixel (auto)"
    }
}

/// Execute `solus doctor` and print a clean, pipe-safe diagnostic summary.
pub fn run_doctor() {
    let d = detect_dependencies();
    let dev = detect_device_profile();
    let caps = detect_player_capabilities();

    let format_tool = |present: bool, bin: &str, arg: &str, missing_msg: &str| -> String {
        if present {
            probe_cmd_version(bin, arg)
                .map(|v| format!("READY ({})", trim_version_line(&v)))
                .unwrap_or_else(|| "READY".to_string())
        } else {
            missing_msg.to_string()
        }
    };

    let mpv_ver = format_tool(d.has_mpv, "mpv", "--version", "MISSING (install mpv)");
    let ytdlp_present = find_binary("yt-dlp").is_some();
    let ytdlp_ver = format_tool(
        ytdlp_present,
        "yt-dlp",
        "--version",
        "optional (recommended for turbo offline downloads)",
    );
    let aria2_present = find_binary("aria2c").is_some();
    let aria2_ver = format_tool(
        aria2_present,
        "aria2c",
        "--version",
        "optional (16x direct-MP4 download accelerator)",
    );
    let ffmpeg_ver = format_tool(
        d.has_ffmpeg,
        "ffmpeg",
        "-version",
        "MISSING (needed for downloads & Zero-Delay SubSync)",
    );
    let anicli_ver = format_tool(
        d.has_ani_cli,
        "ani-cli",
        "-V",
        "optional (built-in providers active)",
    );

    let term_env = std::env::var("TERM").unwrap_or_else(|_| "unknown".to_string());
    let term_prog = std::env::var("TERM_PROGRAM").ok();
    let in_tmux = std::env::var_os("TMUX").is_some();
    let in_screen = std::env::var_os("STY").is_some();
    let in_zellij =
        std::env::var_os("ZELLIJ").is_some() || std::env::var_os("ZELLIJ_SESSION_NAME").is_some();
    let proto_guess = classify_graphics_protocol(
        &term_env,
        term_prog.as_deref(),
        std::env::var_os("KITTY_WINDOW_ID").is_some(),
        std::env::var_os("WEZTERM_EXECUTABLE").is_some(),
        in_tmux,
        in_screen,
        in_zellij,
    );

    #[cfg(unix)]
    let cell_info = Picker::from_termios()
        .map(|p| format!("cell {}x{}px, ", p.font_size.0, p.font_size.1))
        .unwrap_or_default();
    #[cfg(not(unix))]
    let cell_info = String::new();

    let term_gfx = if let Some(ref tp) = term_prog {
        format!("{proto_guess} ({cell_info}TERM={term_env}, TERM_PROGRAM={tp})")
    } else {
        format!("{proto_guess} ({cell_info}TERM={term_env})")
    };

    let cfg_path = Config::config_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let db_path_str = Config::db_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "unknown".to_string());

    println!("Solus v{}", env!("CARGO_PKG_VERSION"));
    println!("  mpv       : {mpv_ver}");
    #[cfg(windows)]
    println!(
        "  mpv.net   : {}",
        if d.has_mpvnet { "READY" } else { "not installed" }
    );
    #[cfg(target_os = "linux")]
    println!(
        "  Celluloid : {}",
        if d.has_celluloid { "READY" } else { "not installed" }
    );
    println!("  ani-cli   : {anicli_ver}");
    println!("  yt-dlp    : {ytdlp_ver}");
    println!("  ffmpeg    : {ffmpeg_ver}");
    println!("  aria2c    : {aria2_ver}");
    println!(
        "  GPU / OS  : {} ({} / {})",
        dev.gpu_label, dev.os_label, dev.display_server
    );
    println!(
        "  Decode    : {} · VO={} · gpu-api={}",
        dev.decode_summary(),
        caps.effective_vo(),
        caps.effective_gpu_api(dev)
    );
    #[cfg(target_os = "linux")]
    println!(
        "  Vulkan ICD: {}",
        if crate::services::platform::has_linux_vulkan_icd() {
            "DETECTED"
        } else {
            "not found (OpenGL fallback active)"
        }
    );
    println!("  Graphics  : {term_gfx}");
    println!("  Config    : {cfg_path}");
    println!("  Database  : {db_path_str}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_trim_version_line_and_graphics_classification() {
        assert_eq!(
            trim_version_line("mpv v0.42.0 Copyright © 2000-2026 mpv/MPlayer projects"),
            "mpv v0.42.0"
        );
        assert_eq!(
            trim_version_line("ffmpeg version n7.1 Copyright (c) 2000-2026 FFmpeg"),
            "ffmpeg version n7.1"
        );
        assert_eq!(
            classify_graphics_protocol("xterm-kitty", None, true, false, false, false, false),
            "Kitty Graphics"
        );
        assert_eq!(
            classify_graphics_protocol("xterm-256color", Some("ghostty"), false, false, false, false, false),
            "Kitty Graphics"
        );
        assert_eq!(
            classify_graphics_protocol("xterm-256color", Some("iTerm.app"), false, false, false, false, false),
            "iTerm2 Inline Images"
        );
        assert_eq!(
            classify_graphics_protocol("xterm-kitty", Some("kitty"), true, false, true, false, false),
            "Halfblocks (multiplexer)"
        );
    }
}
