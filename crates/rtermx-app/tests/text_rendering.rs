//! Main-thread regression tests proving that the real platform GPUI text system
//! (CoreText/`font-kit` on macOS, `CosmicTextSystem` via `wayland`/`x11` on Linux,
//! DirectWrite on Windows) is wired up and actually rasterizes glyphs and paints text.
//!
//! This test uses `harness = false` so it runs on the OS main thread (required by
//! macOS `MacPlatform::new`), preventing silent regression back to `gpui::NoopTextSystem`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{
    AppContext, FontRun, HeadlessAppContext, PlatformTextSystem, RenderGlyphParams, TextSystem,
    font, point, px, size,
};
use rtermx_app::{RtermxApp, TabKind, resolve_terminal_font_family};
use rtermx_core::{
    AppSettings, ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProfileStore,
    ShellSession,
};

fn assert_glyph_rasterizes(
    platform_ts: &Arc<dyn PlatformTextSystem>,
    text_system: &TextSystem,
    family: &str,
    sample_char: char,
    font_size: f32,
) {
    let font_id = text_system.resolve_font(&font(family.to_string()));
    let glyph_id = platform_ts
        .glyph_for_char(font_id, sample_char)
        .unwrap_or_else(|| {
            panic!(
                "font family '{family}' (resolved {font_id:?}) returned no glyph for '{sample_char}'"
            )
        });

    let params = RenderGlyphParams {
        font_id,
        glyph_id,
        font_size: px(font_size),
        subpixel_variant: point(0, 0),
        scale_factor: 2.0,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    };

    let bounds = platform_ts
        .glyph_raster_bounds(&params)
        .unwrap_or_else(|err| {
            panic!("glyph_raster_bounds failed for '{family}'/'{sample_char}': {err:#}")
        });
    assert!(
        bounds.size.width.0 > 0 && bounds.size.height.0 > 0,
        "expected non-empty raster bounds for '{family}'/'{sample_char}', got {:?} \
         (is gpui_platform missing `font-kit` / `wayland` / `x11`?)",
        bounds.size
    );

    let (bitmap_size, bytes) = platform_ts
        .rasterize_glyph(&params, bounds)
        .unwrap_or_else(|err| {
            panic!("rasterize_glyph failed for '{family}'/'{sample_char}': {err:#}")
        });
    assert!(
        bitmap_size.width.0 > 0 && bitmap_size.height.0 > 0,
        "expected non-zero bitmap size for '{family}'/'{sample_char}', got {bitmap_size:?}"
    );
    assert!(
        bytes.iter().any(|&b| b > 0),
        "expected non-blank glyph alpha pixels for '{family}'/'{sample_char}' (got {} zero bytes)",
        bytes.len()
    );
}

fn assert_line_shapes_and_rasterizes(
    platform_ts: &Arc<dyn PlatformTextSystem>,
    text_system: &TextSystem,
    family: &str,
    sample_text: &str,
    font_size: f32,
) {
    let font_id = text_system.resolve_font(&font(family.to_string()));
    let layout = platform_ts.layout_line(
        sample_text,
        px(font_size),
        &[FontRun {
            len: sample_text.len(),
            font_id,
        }],
    );
    assert!(
        f32::from(layout.width) > 0.0 && !layout.runs.is_empty(),
        "expected non-empty line layout for '{sample_text}' in '{family}'"
    );

    let mut rasterized_any = false;
    for run in &layout.runs {
        for glyph in &run.glyphs {
            let params = RenderGlyphParams {
                font_id: run.font_id,
                glyph_id: glyph.id,
                font_size: px(font_size),
                subpixel_variant: point(0, 0),
                scale_factor: 2.0,
                is_emoji: glyph.is_emoji,
                subpixel_rendering: false,
                dilation: 0,
            };
            if let Ok(bounds) = platform_ts.glyph_raster_bounds(&params)
                && bounds.size.width.0 > 0
                && bounds.size.height.0 > 0
                && let Ok((_, bytes)) = platform_ts.rasterize_glyph(&params, bounds)
                && bytes.iter().any(|&b| b > 0)
            {
                rasterized_any = true;
                break;
            }
        }
        if rasterized_any {
            break;
        }
    }
    assert!(
        rasterized_any,
        "expected at least one shaped glyph in '{sample_text}' to rasterize non-blank pixels"
    );
}

#[derive(Clone, Copy)]
struct LogicalRect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

fn count_matching_pixels_in_rect(
    raw_rgba: &[u8],
    img_size: (u32, u32),
    win_size: (f32, f32),
    rect: LogicalRect,
    predicate: impl Fn(u8, u8, u8) -> bool,
) -> usize {
    let (img_w, img_h) = img_size;
    let scale_x = img_w as f32 / win_size.0;
    let scale_y = img_h as f32 / win_size.1;
    let px0 = ((rect.x0 * scale_x).floor().max(0.0) as u32).min(img_w);
    let py0 = ((rect.y0 * scale_y).floor().max(0.0) as u32).min(img_h);
    let px1 = ((rect.x1 * scale_x).ceil().max(0.0) as u32).min(img_w);
    let py1 = ((rect.y1 * scale_y).ceil().max(0.0) as u32).min(img_h);

    let mut count = 0usize;
    for y in py0..py1 {
        for x in px0..px1 {
            let idx = ((y * img_w + x) * 4) as usize;
            if predicate(raw_rgba[idx], raw_rgba[idx + 1], raw_rgba[idx + 2]) {
                count += 1;
            }
        }
    }
    count
}

fn main() {
    if std::env::args().any(|arg| arg == "--list") {
        println!("text_rendering: test");
        return;
    }

    let start = Instant::now();
    // Use `current_platform(false)` — matching `gpui_platform::application()` in `main.rs` —
    // because `WindowsPlatform::new(true)` intentionally instantiates `NoopTextSystem`, whereas
    // `current_platform(false)` initializes `AppleTextSystem` (macOS), `CosmicTextSystem` (Linux,
    // without touching X11/Wayland until `run()`), and `DirectWriteTextSystem` (Windows).
    let platform = gpui_platform::current_platform(false);
    let platform_ts = platform.text_system();

    // 1. Verify the compiled platform text system is real (never gpui::NoopTextSystem).
    let font_names = platform_ts.all_font_names();
    assert!(
        !font_names.is_empty(),
        "platform text system reported 0 font families — gpui_platform is likely missing `font-kit` (macOS) or `wayland`/`x11` (Linux)"
    );

    let text_system = TextSystem::new(platform_ts.clone());
    assert_glyph_rasterizes(&platform_ts, &text_system, ".SystemUIFont", 'A', 14.0);
    assert_glyph_rasterizes(&platform_ts, &text_system, ".SystemUIFont", 'r', 16.0);

    let default_term_font = AppSettings::default().embedded_font_family;
    let resolved_term_font = resolve_terminal_font_family(&default_term_font, &font_names);
    let resolved_generic_mono = resolve_terminal_font_family("monospace", &font_names);
    assert_ne!(
        resolved_generic_mono.to_ascii_lowercase(),
        "monospace",
        "generic 'monospace' alias should resolve to a concrete installed monospace font family"
    );
    assert_glyph_rasterizes(&platform_ts, &text_system, &resolved_term_font, 'M', 13.0);
    assert_glyph_rasterizes(&platform_ts, &text_system, &resolved_term_font, '0', 13.0);
    assert_glyph_rasterizes(
        &platform_ts,
        &text_system,
        &resolved_generic_mono,
        'M',
        13.0,
    );

    assert_line_shapes_and_rasterizes(
        &platform_ts,
        &text_system,
        ".SystemUIFont",
        "rtermx GPUI",
        14.0,
    );
    assert_line_shapes_and_rasterizes(
        &platform_ts,
        &text_system,
        &resolved_term_font,
        "echo hello_rtermx",
        13.0,
    );
    #[cfg(target_os = "macos")]
    assert_line_shapes_and_rasterizes(
        &platform_ts,
        &text_system,
        ".SystemUIFont",
        "中文终端测试",
        14.0,
    );

    // 2. Render full RtermxApp in a real HeadlessAppContext using the platform text system
    //    and (when available, e.g. Metal on macOS) capture GPU screenshots to verify actual text pixels.
    let renderer_available = Arc::new(AtomicBool::new(false));
    let renderer_init_error = Arc::new(Mutex::new(None::<String>));
    let renderer_available_cb = Arc::clone(&renderer_available);
    let renderer_init_error_cb = Arc::clone(&renderer_init_error);
    let mut cx = HeadlessAppContext::with_platform(platform_ts, Arc::new(()), move || {
        match gpui_platform::current_headless_renderer() {
            Ok(Some(renderer)) => {
                renderer_available_cb.store(true, Ordering::Release);
                Ok(Some(renderer))
            }
            Ok(None) => Ok(None),
            Err(err) => {
                if let Ok(mut guard) = renderer_init_error_cb.lock() {
                    *guard = Some(format!("{err:#}"));
                }
                Ok(None)
            }
        }
    });

    let mut store = ProfileStore::with_starter_profiles();
    store
        .add(ConnectionProfile::new(
            "local-render-test",
            "Render Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();

    let win_w = 1260.0f32;
    let win_h = 780.0f32;
    let window = cx
        .open_window(size(px(win_w), px(win_h)), |_window, cx| {
            cx.new(|cx| RtermxApp::new(store, cx))
        })
        .expect("failed to open headless RtermxApp window");
    cx.run_until_parked();

    let has_renderer = renderer_available.load(Ordering::Acquire);
    let init_err = renderer_init_error
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    #[cfg(target_os = "macos")]
    assert!(
        has_renderer,
        "expected Metal headless renderer on macOS, got error: {init_err:?}"
    );

    let title_rect = LogicalRect {
        x0: 10.0,
        y0: 6.0,
        x1: 90.0,
        y1: 38.0,
    };
    let heading_rect = LogicalRect {
        x0: 310.0,
        y0: 90.0,
        x1: 560.0,
        y1: 155.0,
    };

    // 2a. Dark mode Welcome view: light text pixels on dark surfaces (#161b22 / #0d1117).
    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("welcome dark draw failed");

    if has_renderer {
        let welcome_dark = cx
            .capture_screenshot(window.into())
            .expect("welcome dark screenshot capture failed");
        let img_size = welcome_dark.dimensions();
        assert!(img_size.0 > 0 && img_size.1 > 0, "empty screenshot");

        let title_bright = count_matching_pixels_in_rect(
            welcome_dark.as_raw(),
            img_size,
            (win_w, win_h),
            title_rect,
            |r, g, b| r >= 160 && g >= 160 && b >= 160,
        );
        assert!(
            title_bright > 15,
            "expected rendered 'rtermx' title text pixels in dark top bar, found only {title_bright}"
        );

        let heading_bright = count_matching_pixels_in_rect(
            welcome_dark.as_raw(),
            img_size,
            (win_w, win_h),
            heading_rect,
            |r, g, b| r >= 160 && g >= 160 && b >= 160,
        );
        assert!(
            heading_bright > 40,
            "expected rendered 'Welcome to rtermx' heading pixels in dark mode, found only {heading_bright}"
        );
    }

    // 2b. Light mode Welcome view: dark text pixels (#1f2328) on light surfaces (#ffffff / #f6f8fa).
    let view = window.entity(&cx).expect("window entity");
    cx.update_entity(&view, |app, cx| {
        app.toggle_theme();
        cx.notify();
    });
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("welcome light draw failed");

    if has_renderer {
        let welcome_light = cx
            .capture_screenshot(window.into())
            .expect("welcome light screenshot capture failed");
        let img_size = welcome_light.dimensions();

        let title_dark = count_matching_pixels_in_rect(
            welcome_light.as_raw(),
            img_size,
            (win_w, win_h),
            title_rect,
            |r, g, b| r <= 90 && g <= 90 && b <= 90,
        );
        assert!(
            title_dark > 15,
            "expected dark 'rtermx' title text pixels in light top bar, found only {title_dark}"
        );

        let heading_dark = count_matching_pixels_in_rect(
            welcome_light.as_raw(),
            img_size,
            (win_w, win_h),
            heading_rect,
            |r, g, b| r <= 90 && g <= 90 && b <= 90,
        );
        assert!(
            heading_dark > 40,
            "expected dark 'Welcome to rtermx' heading pixels in light mode, found only {heading_dark}"
        );
    }

    // Switch back to dark mode and verify live PTY terminal output renders text glyphs.
    cx.update_entity(&view, |app, cx| {
        app.toggle_theme();
        let profile = app.store().get("local-render-test").unwrap().clone();
        app.open_profile(profile);
        app.send_active_terminal_command(Some("echo RTERMX_RENDERED_TEXT_OK".into()));
        cx.notify();
    });
    cx.run_until_parked();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut pty_ready = false;
    while Instant::now() < deadline {
        pty_ready = cx.read_entity(&view, |app, _| {
            if let Some(tab) = app.active_tab()
                && let TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                return session
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.contains("RTERMX_RENDERED_TEXT_OK"));
            }
            false
        });
        if pty_ready {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        pty_ready,
        "expected PTY command output in LocalTerminal tab"
    );

    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("terminal draw failed");

    if has_renderer {
        let term_img = cx
            .capture_screenshot(window.into())
            .expect("terminal screenshot capture failed");
        let img_size = term_img.dimensions();

        // Terminal viewport occupies roughly x: 305..1240, y: 125..690 on bg_terminal (#0a0e14).
        // Rendered terminal text uses text_terminal (#d9e6f2).
        let term_bright = count_matching_pixels_in_rect(
            term_img.as_raw(),
            img_size,
            (win_w, win_h),
            LogicalRect {
                x0: 305.0,
                y0: 125.0,
                x1: 900.0,
                y1: 260.0,
            },
            |r, g, b| r >= 160 && g >= 160 && b >= 160,
        );
        assert!(
            term_bright > 60,
            "expected rendered terminal output glyph pixels in terminal viewport, found only {term_bright}"
        );
    } else if let Some(err) = init_err {
        eprintln!("note: GPU screenshot assertions skipped (headless renderer unavailable: {err})");
    }

    println!(
        "text_rendering OK ({} system font families, term font '{}', verified in {:?})",
        font_names.len(),
        resolved_term_font,
        start.elapsed()
    );
}
