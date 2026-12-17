use gpui::{
    App, AppContext, Bounds, Focusable, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
use rtermx_app::RtermxApp;

fn main() {
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            if cx.text_system().all_font_names().is_empty() {
                eprintln!(
                    "warning: GPUI text system reported 0 fonts; text may not render \
                     (ensure `gpui_platform` enables `font-kit` on macOS and `wayland`/`x11` on Linux)"
                );
            }
            let bounds = Bounds::centered(None, size(px(1260.0), px(780.0)), cx);
            cx.spawn(async move |cx| {
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("rtermx".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                if let Err(err) = cx
                    .open_window(options, |window, cx| {
                        let view = cx.new(RtermxApp::load_default);
                        let focus_handle = view.read(cx).focus_handle(cx);
                        window.focus(&focus_handle, cx);
                        view
                    })
                    .await
                {
                    eprintln!("failed to open rtermx GPUI window: {err:#}");
                }
            })
            .detach();
            cx.activate(true);
        });
}
